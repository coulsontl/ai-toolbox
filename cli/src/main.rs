mod args;
mod discovery;
mod http_client;

use std::io::Read;

use args::{
    ApiKeyScope, CatalogCommand, ChannelCommand, ChannelFields, Cli, CliCommand, Command,
    ConfigCommand, ConfigMode, GatewayCommand, McpCommand, McpCreateFields, McpUpdateFields,
    ModelCommand,
    PersonaAppendPosition, PersonaCommand, PersonaCreateFields, PersonaImportFields, PersonaMode,
    PersonaScopeMode, PersonaSettingsFields, PersonaTargetKind, PersonaUpdateFields,
    PluginApiKeyIpBansCommand, PluginApiKeysCommand, PluginCheckinCommand, PluginCommand,
    PluginPagePolicyCommand,
    PluginRateLimitCommand, PluginSearchCommand, PluginSearchConfigFields, PluginSettingsFields,
    PluginTaskCaptchaCommand, PluginTaskCaptchaServiceCommand, PluginTaskNotifyCommand,
    PluginTaskScriptsCommand, PluginTasksCommand, PricingCommand, PrivacyCommand, PromptCommand,
    TaskCaptchaPreset, TaskCaptchaProxyMode,
    ProviderCommand, ProviderFields, ReaderCommand, RouteCommand, RouteFields, SkillsCommand,
    TaskCreateFields, TaskUpdateFields, TakeoverMode, UiStorageCommand,
};
use http_client::{encode_query, encode_segment, Client, Method, RemoteError, TransportError};
use serde_json::{json, Map, Value};

fn main() {
    // Clap's generated parser for the full command tree overflows the 1 MiB
    // Windows main-thread stack in debug builds, so run the CLI on a roomier
    // worker thread (panic payloads and exit codes propagate unchanged).
    match std::thread::Builder::new()
        .name("aitoolbox".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(run_cli)
    {
        Ok(worker) => {
            if let Err(panic) = worker.join() {
                std::panic::resume_unwind(panic);
            }
        }
        Err(error) => {
            eprintln!("aitoolbox: failed to start worker thread: {error}");
            std::process::exit(1);
        }
    }
}

fn run_cli() {
    let cli = match <Cli as clap::Parser>::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Clap already distinguishes --help/--version; usage errors exit 2.
            error.exit();
        }
    };
    match run(&cli) {
        Ok(value) => {
            print_value(cli.json, &value);
        }
        Err(failure) => {
            let code = failure.exit_code();
            if cli.json {
                eprintln!("{}", failure_json(&failure));
            } else {
                eprintln!("aitoolbox: {}", failure.message());
            }
            std::process::exit(code);
        }
    }
}

#[derive(Debug)]
enum Failure {
    Usage(String),
    Unavailable(String),
    Denied(RemoteError),
    Failed(RemoteError),
}

impl Failure {
    fn exit_code(&self) -> i32 {
        match self {
            Failure::Usage(_) => 2,
            Failure::Unavailable(_) => 3,
            Failure::Denied(_) => 4,
            Failure::Failed(_) => 5,
        }
    }

    /// The stable machine code written to `--json`. Server codes pass through
    /// unchanged (`approval_denied`, `approval_timeout`, `read_only`,
    /// `unsupported`, ...); local failures get a CLI-local code.
    fn code(&self) -> &str {
        match self {
            Failure::Usage(_) => "usage_error",
            Failure::Unavailable(_) => "app_not_running",
            Failure::Denied(error) | Failure::Failed(error) => &error.code,
        }
    }

    fn message(&self) -> &str {
        match self {
            Failure::Usage(message) | Failure::Unavailable(message) => message,
            Failure::Denied(error) | Failure::Failed(error) => &error.message,
        }
    }

    fn details(&self) -> Option<&Value> {
        match self {
            Failure::Usage(_) | Failure::Unavailable(_) => None,
            Failure::Denied(error) | Failure::Failed(error) => error.details.as_ref(),
        }
    }
}

/// `--json` error envelope. `details` is included only when the server supplied
/// structured context (for example a partially failed Skill update), so the
/// existing two-key error shape stays unchanged for every other failure.
fn failure_json(failure: &Failure) -> Value {
    let mut error = Map::new();
    error.insert("code".to_string(), json!(failure.code()));
    error.insert("message".to_string(), json!(failure.message()));
    if let Some(details) = failure.details() {
        error.insert("details".to_string(), details.clone());
    }
    json!({ "error": error })
}

impl From<TransportError> for Failure {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unavailable(message) => Failure::Unavailable(message),
            TransportError::Denied(error) => Failure::Denied(error),
            TransportError::Failed(error) => Failure::Failed(error),
        }
    }
}

fn run(cli: &Cli) -> Result<Value, Failure> {
    match &cli.command {
        Command::Status => {
            let client = connect(cli)?;
            Ok(client.request(Method::Get, "/v1/status", None)?.body)
        }
        Command::Plugin { command } => run_plugin(cli, command),
        Command::Reader { command } => run_reader(cli, command),
        Command::Cli { command } => run_cli_command(cli, command),
        Command::Provider { command } => run_provider(cli, command),
        Command::Model { command } => run_model(cli, command),
        Command::Config { command } => run_config(cli, command),
        Command::Prompt { command } => run_prompt(cli, command),
        Command::Gateway { command } => run_gateway(cli, command),
        Command::Route { command } => run_route(cli, command),
        Command::Channel { command } => run_channel(cli, command),
        Command::Persona { command } => run_persona(cli, command),
        Command::Settings { json_body } => run_app_settings(cli, json_body),
        Command::Privacy { command } => run_privacy(cli, command),
        Command::Pricing { command } => run_pricing(cli, command),
        Command::Catalog { command } => run_catalog(cli, command),
        Command::Skills { command } => run_skills(cli, command),
        Command::Mcp { command, .. } => run_mcp(cli, command),
        Command::UiStorage { command } => run_ui_storage(cli, command),
    }
}

fn connect(cli: &Cli) -> Result<Client, Failure> {
    connect_with_timeout(cli, cli.timeout)
}

fn connect_with_timeout(cli: &Cli, timeout_secs: u64) -> Result<Client, Failure> {
    let path = cli
        .control_file
        .clone()
        .unwrap_or_else(discovery::default_path);
    let discovery = discovery::read(&path).map_err(Failure::Unavailable)?;
    let (host, port) = discovery.endpoint().map_err(Failure::Unavailable)?;
    Ok(Client::new(host, port, discovery.token, timeout_secs))
}

/// `bun add` can legitimately run for up to five minutes. Keep the local
/// socket alive long enough for one update, or for an update-all pass.
fn plugin_command_timeout(command: &PluginCommand, base: u64) -> u64 {
    match command {
        PluginCommand::Update {
            check_only: false,
            id: Some(_),
        } => base.max(600),
        PluginCommand::Update {
            check_only: false,
            id: None,
        } => base.max(1800),
        // Task runs, actions and script previews may wait for a full 5-minute
        // task timeout.
        PluginCommand::Tasks { command } => plugin_tasks_timeout(command, base),
        // A plan run signs in every eligible account (and waits on the plugin).
        PluginCommand::Checkin {
            command: PluginCheckinCommand::PlanRun { .. },
        } => base.max(330),
        PluginCommand::AccountCheckin { .. } => base.max(330),
        // Search queries and page fetches fan out to plugin sources with their
        // own per-source timeouts; keep the local socket alive long enough.
        PluginCommand::Search {
            command: PluginSearchCommand::Query { .. } | PluginSearchCommand::Fetch { .. },
        } => base.max(180),
        _ => base,
    }
}

/// A task run/action may wait for an event task's full 5-minute timeout, and
/// a script preview runs the script with the same timeout.
fn plugin_tasks_timeout(command: &PluginTasksCommand, base: u64) -> u64 {
    match command {
        PluginTasksCommand::Run { .. } | PluginTasksCommand::Action { .. } => base.max(330),
        PluginTasksCommand::Scripts {
            command: PluginTaskScriptsCommand::Preview { .. },
        } => base.max(330),
        _ => base,
    }
}

fn require_non_empty<'a>(value: &'a str, label: &str) -> Result<&'a str, Failure> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(Failure::Usage(format!("{label} cannot be empty")))
    } else {
        Ok(trimmed)
    }
}

fn normalized_non_empty_list(values: &[String], label: &str) -> Result<Vec<String>, Failure> {
    values
        .iter()
        .map(|value| require_non_empty(value, label).map(str::to_string))
        .collect()
}

/// Validates the new plugin search/ops commands before reading the discovery
/// file so blank positional arguments fail locally with exit code 2 even when
/// the desktop app is not running.
fn validate_plugin_command(command: &PluginCommand) -> Result<(), Failure> {
    match command {
        PluginCommand::Search { command } => match command {
            PluginSearchCommand::Source { source_key, .. } => {
                require_non_empty(source_key, "source key")?;
            }
            PluginSearchCommand::Query {
                queries,
                mode,
                channels,
                ..
            } => {
                for query in queries {
                    require_non_empty(query, "search query")?;
                }
                if let Some(mode) = mode {
                    require_non_empty(mode, "mode")?;
                }
                for channel in channels {
                    require_non_empty(channel, "channel")?;
                }
            }
            PluginSearchCommand::Fetch { urls, channels } => {
                for url in urls {
                    require_non_empty(url, "URL")?;
                }
                for channel in channels {
                    require_non_empty(channel, "channel")?;
                }
            }
            _ => {}
        },
        PluginCommand::ProviderAccountStrategy { provider, strategy } => {
            require_non_empty(provider, "provider")?;
            require_non_empty(strategy, "strategy")?;
        }
        PluginCommand::ProviderProxy { provider, mode, .. } => {
            require_non_empty(provider, "provider")?;
            require_non_empty(mode, "proxy mode")?;
        }
        PluginCommand::ProviderOverrides {
            provider,
            json_body,
            clear,
        } => {
            require_non_empty(provider, "provider")?;
            if !*clear {
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
        }
        PluginCommand::ProviderTransformOptions {
            provider,
            json_body,
            clear,
        } => {
            require_non_empty(provider, "provider")?;
            if !*clear {
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
        }
        PluginCommand::AccountProxy {
            provider,
            account,
            mode,
            ..
        } => {
            require_non_empty(provider, "provider")?;
            require_non_empty(account, "account")?;
            require_non_empty(mode, "proxy mode")?;
        }
        PluginCommand::AccountEnable {
            account, plugin_id, ..
        }
        | PluginCommand::AccountDisable {
            account, plugin_id, ..
        } => {
            require_non_empty(account, "account")?;
            require_non_empty(plugin_id, "plugin id")?;
        }
        PluginCommand::AccountReorder {
            provider,
            plugin_id,
            account_keys,
        } => {
            require_non_empty(provider, "provider")?;
            require_non_empty(plugin_id, "plugin id")?;
            for account_key in account_keys {
                require_non_empty(account_key, "account key")?;
            }
        }
        PluginCommand::ChannelSort { mode, .. } | PluginCommand::PageSort { mode, .. } => {
            if let Some(mode) = mode {
                require_non_empty(mode, "sort mode")?;
            }
        }
        PluginCommand::Market {
            market_id,
            search,
            kind,
        } => {
            if let Some(market_id) = market_id {
                require_non_empty(market_id, "market id")?;
            }
            if let Some(search) = search {
                require_non_empty(search, "search text")?;
            }
            if let Some(kind) = kind {
                require_non_empty(kind, "kind")?;
            }
        }
        PluginCommand::PagePolicy { command } => match command {
            PluginPagePolicyCommand::Get { plugin_id } => {
                require_non_empty(plugin_id, "plugin id")?;
            }
            PluginPagePolicyCommand::Set {
                plugin_id,
                allow_external_csp,
                allow_same_origin,
            } => {
                require_non_empty(plugin_id, "plugin id")?;
                if allow_external_csp.is_none() && allow_same_origin.is_none() {
                    return Err(Failure::Usage(
                        "plugin page-policy set needs --allow-external-csp or --allow-same-origin"
                            .to_string(),
                    ));
                }
            }
        },
        PluginCommand::ApiKeys { command } => match command {
            PluginApiKeysCommand::Create {
                channels,
                channel_scope,
                tools,
                tool_scope,
                expires_at,
                allowed_models,
                window_mode,
                ..
            } => {
                validate_api_key_scope_flags(*channel_scope, channels, *tool_scope, tools, true)?;
                validate_api_key_access_flags(expires_at.as_deref(), allowed_models)?;
                validate_api_key_window_mode(window_mode.as_deref())?;
            }
            PluginApiKeysCommand::Update {
                channels,
                channel_scope,
                tools,
                tool_scope,
                expires_at,
                allowed_models,
                window_mode,
                ..
            } => {
                validate_api_key_scope_flags(*channel_scope, channels, *tool_scope, tools, false)?;
                validate_api_key_access_flags(expires_at.as_deref(), allowed_models)?;
                validate_api_key_window_mode(window_mode.as_deref())?;
            }
            PluginApiKeysCommand::LimitStatus { id }
            | PluginApiKeysCommand::ResetRateLimit { id } => {
                require_non_empty(id, "API key id")?;
            }
            PluginApiKeysCommand::IpBans { command } => match command {
                PluginApiKeyIpBansCommand::Policy { json_body, .. } => {
                    if let Some(json_body) = json_body {
                        require_non_empty(json_body, "--json-body")?;
                    }
                }
                PluginApiKeyIpBansCommand::Ban { ip, .. }
                | PluginApiKeyIpBansCommand::Unban { ip, .. } => {
                    require_non_empty(ip, "IP address")?;
                }
                PluginApiKeyIpBansCommand::List | PluginApiKeyIpBansCommand::Clear { .. } => {}
            },
            _ => {}
        },
        PluginCommand::Tasks { command } => validate_plugin_tasks_command(command)?,
        PluginCommand::RateLimit { command } => validate_plugin_rate_limit_command(command)?,
        _ => {}
    }
    Ok(())
}

/// Validates the per-channel rate-limit commands before the CLI reads the
/// discovery file so blank ids and malformed flags fail locally with exit code
/// 2 even when the desktop app is not running.
fn validate_plugin_rate_limit_command(command: &PluginRateLimitCommand) -> Result<(), Failure> {
    match command {
        PluginRateLimitCommand::List => Ok(()),
        PluginRateLimitCommand::Get { channel_id } => {
            require_non_empty(channel_id, "channel id")?;
            Ok(())
        }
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
        } => {
            require_non_empty(channel_id, "channel id")?;
            if let Some(scope) = scope {
                match scope.trim() {
                    "channel" | "per_credential" => {}
                    _ => {
                        return Err(Failure::Usage(
                            "--scope must be channel or per_credential".to_string(),
                        ))
                    }
                }
            }
            if let Some(window_mode) = window_mode {
                match window_mode.trim() {
                    "fixed" | "sliding" => {}
                    _ => {
                        return Err(Failure::Usage(
                            "--window-mode must be fixed or sliding".to_string(),
                        ))
                    }
                }
            }
            if let Some(raw) = model_rules_json {
                parse_model_rules_json(raw)?;
            }
            if !*clear
                && scope.is_none()
                && window_mode.is_none()
                && rpm.is_none()
                && rph.is_none()
                && rpd.is_none()
                && tpm.is_none()
                && max_concurrent.is_none()
                && queue_size.is_none()
                && queue_timeout_ms.is_none()
                && model_rules_json.is_none()
            {
                return Err(Failure::Usage(
                    "plugin rate-limit set needs at least one rate limit flag or --clear"
                        .to_string(),
                ));
            }
            Ok(())
        }
        PluginRateLimitCommand::Reset { channel_id, subject } => {
            require_non_empty(channel_id, "channel id")?;
            if let Some(subject) = subject {
                require_non_empty(subject, "subject key")?;
            }
            Ok(())
        }
    }
}

/// Validates the API-key channel/tool scope flags before the CLI reads the
/// discovery file or talks to the control API.
fn validate_api_key_scope_flags(
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    creating: bool,
) -> Result<(), Failure> {
    for tool in tools {
        require_non_empty(tool, "MCP tool")?;
    }
    if channels.is_empty() {
        if creating && channel_scope == Some(ApiKeyScope::Selected) {
            return Err(Failure::Usage(
                "plugin api-keys create --channel-scope selected needs --channel".to_string(),
            ));
        }
    } else if matches!(channel_scope, Some(ApiKeyScope::All | ApiKeyScope::None)) {
        return Err(Failure::Usage(
            "--channel cannot be combined with --channel-scope all or none".to_string(),
        ));
    }
    if tools.is_empty() {
        if creating && tool_scope == Some(ApiKeyScope::Selected) {
            return Err(Failure::Usage(
                "plugin api-keys create --tool-scope selected needs --tool".to_string(),
            ));
        }
    } else if matches!(tool_scope, Some(ApiKeyScope::All | ApiKeyScope::None)) {
        return Err(Failure::Usage(
            "--tool cannot be combined with --tool-scope all or none".to_string(),
        ));
    }
    Ok(())
}

/// Validates the API-key expiration and model allowlist flags locally.
fn validate_api_key_access_flags(
    expires_at: Option<&str>,
    allowed_models: &[String],
) -> Result<(), Failure> {
    if let Some(expires_at) = expires_at {
        if expires_at.trim().is_empty() {
            return Err(Failure::Usage(
                "--expires-at must not be empty; use --clear-expires-at to remove an expiration"
                    .to_string(),
            ));
        }
    }
    for model in allowed_models {
        require_non_empty(model, "allowed model")?;
    }
    Ok(())
}

/// `--window-mode` only accepts `fixed` or `sliding` (trimmed), like the
/// channel rate-limit command.
fn validate_api_key_window_mode(window_mode: Option<&str>) -> Result<(), Failure> {
    if let Some(window_mode) = window_mode {
        match window_mode.trim() {
            "fixed" | "sliding" => {}
            _ => {
                return Err(Failure::Usage(
                    "--window-mode must be fixed or sliding".to_string(),
                ))
            }
        }
    }
    Ok(())
}

/// Validates the scheduled-task commands before the CLI reads the discovery
/// file so blank arguments and flag-shape errors fail locally with exit code 2
/// even when the desktop app is not running.
fn validate_plugin_tasks_command(command: &PluginTasksCommand) -> Result<(), Failure> {
    match command {
        PluginTasksCommand::List => {}
        PluginTasksCommand::Get { id }
        | PluginTasksCommand::Delete { id }
        | PluginTasksCommand::Duplicate { id }
        | PluginTasksCommand::Run { id }
        | PluginTasksCommand::Stop { id }
        | PluginTasksCommand::RunsClear { id } => {
            require_non_empty(id, "task id")?;
        }
        PluginTasksCommand::Runs { id, .. } => {
            require_non_empty(id, "task id")?;
        }
        PluginTasksCommand::Create { fields } => validate_task_create_fields(fields)?,
        PluginTasksCommand::Set { id, fields } => {
            require_non_empty(id, "task id")?;
            validate_task_update_fields(fields)?;
        }
        PluginTasksCommand::Action {
            id,
            action_id,
            json_body,
        } => {
            require_non_empty(id, "task id")?;
            require_non_empty(action_id, "action id")?;
            if let Some(source) = json_body {
                require_non_empty(source, "--json-body")?;
            }
        }
        PluginTasksCommand::CronPreview {
            expr,
            timezone,
            ..
        } => {
            require_non_empty(expr, "cron expression")?;
            if let Some(timezone) = timezone {
                require_non_empty(timezone, "timezone")?;
            }
        }
        PluginTasksCommand::Scripts { command } => match command {
            PluginTaskScriptsCommand::List => {}
            PluginTaskScriptsCommand::Get { id } | PluginTaskScriptsCommand::Delete { id } => {
                require_non_empty(id, "task script id")?;
            }
            PluginTaskScriptsCommand::Export { id, output } => {
                require_non_empty(id, "task script id")?;
                if let Some(output) = output {
                    require_non_empty(output, "output path")?;
                }
            }
            PluginTaskScriptsCommand::Import { source }
            | PluginTaskScriptsCommand::Parse { source } => {
                require_non_empty(source, "source")?;
            }
            PluginTaskScriptsCommand::Save { json_body } => {
                require_non_empty(json_body, "--json-body")?;
            }
            PluginTaskScriptsCommand::Patch {
                id,
                enable,
                disable,
                notify_allowed,
            } => {
                require_non_empty(id, "task script id")?;
                if *enable && *disable {
                    return Err(Failure::Usage(
                        "--enable and --disable cannot be combined".to_string(),
                    ));
                }
                if !*enable && !*disable && notify_allowed.is_none() {
                    return Err(Failure::Usage(
                        "Provide at least one of --enable, --disable or --notify-allowed"
                            .to_string(),
                    ));
                }
            }
            PluginTaskScriptsCommand::Preview {
                script_id,
                file,
                json_body,
                action,
                values_json,
                source_task_id,
            } => {
                let source_count = usize::from(script_id.is_some())
                    + usize::from(file.is_some())
                    + usize::from(json_body.is_some());
                if source_count != 1 {
                    return Err(Failure::Usage(
                        "Provide exactly one of --script-id, --file or --json-body".to_string(),
                    ));
                }
                if let Some(script_id) = script_id {
                    require_non_empty(script_id, "task script id")?;
                }
                if let Some(file) = file {
                    require_non_empty(file, "--file")?;
                }
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
                if let Some(action) = action {
                    require_non_empty(action, "action id")?;
                }
                if let Some(source_task_id) = source_task_id {
                    require_non_empty(source_task_id, "source task id")?;
                }
                if let Some(values_json) = values_json {
                    require_non_empty(values_json, "--values-json")?;
                    if values_json.as_str() == "-"
                        && (file.as_deref() == Some("-")
                            || json_body.as_deref() == Some("-"))
                    {
                        return Err(Failure::Usage(
                            "--values-json - cannot be combined with --file - or --json-body - (both read stdin)"
                                .to_string(),
                        ));
                    }
                }
            }
        },
        PluginTasksCommand::Notify { command } => match command {
            PluginTaskNotifyCommand::Get => {}
            PluginTaskNotifyCommand::Set {
                desktop_enabled,
                json_body,
            } => {
                if desktop_enabled.is_none() && json_body.is_none() {
                    return Err(Failure::Usage(
                        "Provide at least one of --desktop-enabled or --json-body".to_string(),
                    ));
                }
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
            PluginTaskNotifyCommand::Test {
                channel,
                channel_id,
                json_body,
            } => {
                require_non_empty(channel, "channel")?;
                if let Some(channel_id) = channel_id {
                    require_non_empty(channel_id, "channel id")?;
                }
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
            PluginTaskNotifyCommand::Send {
                title,
                body,
                body_stdin,
                json_body,
            } => {
                if *body_stdin && json_body.as_deref() == Some("-") {
                    return Err(Failure::Usage(
                        "--body-stdin cannot be combined with --json-body - (both read stdin)"
                            .to_string(),
                    ));
                }
                if json_body.is_none() && title.is_none() && body.is_none() && !*body_stdin {
                    return Err(Failure::Usage(
                        "Provide --title, --body, --body-stdin or --json-body".to_string(),
                    ));
                }
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
        },
        PluginTasksCommand::Captcha { command } => match command {
            PluginTaskCaptchaCommand::Get => {}
            PluginTaskCaptchaCommand::Set {
                enabled,
                proxy_mode,
                proxy_profile_id,
                json_body,
            } => {
                if enabled.is_none()
                    && proxy_mode.is_none()
                    && proxy_profile_id.is_none()
                    && json_body.is_none()
                {
                    return Err(Failure::Usage(
                        "Provide at least one of --enabled, --proxy-mode, --proxy-profile-id or --json-body"
                            .to_string(),
                    ));
                }
                validate_captcha_proxy_flags(*proxy_mode, proxy_profile_id.as_deref())?;
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
            PluginTaskCaptchaCommand::Test {
                service_id,
                json_body,
            } => {
                if let Some(service_id) = service_id {
                    require_non_empty(service_id, "--service-id")?;
                }
                if let Some(json_body) = json_body {
                    require_non_empty(json_body, "--json-body")?;
                }
            }
            PluginTaskCaptchaCommand::Service { command } => match command {
                PluginTaskCaptchaServiceCommand::Add {
                    name,
                    base_url,
                    timeout_secs,
                    api_key_env,
                    api_key_stdin,
                    json_body,
                    ..
                } => {
                    if api_key_env.is_some() && *api_key_stdin {
                        return Err(Failure::Usage(
                            "--api-key-env and --api-key-stdin cannot be combined".to_string(),
                        ));
                    }
                    if *api_key_stdin && json_body.as_deref() == Some("-") {
                        return Err(Failure::Usage(
                            "--api-key-stdin cannot be combined with --json-body - (both read stdin)"
                                .to_string(),
                        ));
                    }
                    if let Some(env_name) = api_key_env {
                        read_captcha_env_key(env_name)?;
                    }
                    if let Some(name) = name {
                        require_non_empty(name, "--name")?;
                    }
                    if let Some(base_url) = base_url {
                        require_non_empty(base_url, "--base-url")?;
                    }
                    if let Some(seconds) = timeout_secs {
                        validate_captcha_timeout_secs(*seconds)?;
                    }
                    if let Some(json_body) = json_body {
                        require_non_empty(json_body, "--json-body")?;
                    }
                }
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
                } => {
                    require_non_empty(service_id, "service id")?;
                    if name.is_none()
                        && preset.is_none()
                        && base_url.is_none()
                        && timeout_secs.is_none()
                        && enabled.is_none()
                        && !*clear_api_key
                        && api_key_env.is_none()
                        && !*api_key_stdin
                        && json_body.is_none()
                    {
                        return Err(Failure::Usage(
                            "Provide at least one of --name, --preset, --base-url, --timeout-secs, --enabled, --clear-api-key, --api-key-env, --api-key-stdin or --json-body"
                                .to_string(),
                        ));
                    }
                    if api_key_env.is_some() && *api_key_stdin {
                        return Err(Failure::Usage(
                            "--api-key-env and --api-key-stdin cannot be combined".to_string(),
                        ));
                    }
                    if *clear_api_key && (api_key_env.is_some() || *api_key_stdin) {
                        return Err(Failure::Usage(
                            "--clear-api-key cannot be combined with --api-key-env or --api-key-stdin"
                                .to_string(),
                        ));
                    }
                    if *api_key_stdin && json_body.as_deref() == Some("-") {
                        return Err(Failure::Usage(
                            "--api-key-stdin cannot be combined with --json-body - (both read stdin)"
                                .to_string(),
                        ));
                    }
                    if let Some(env_name) = api_key_env {
                        read_captcha_env_key(env_name)?;
                    }
                    if let Some(name) = name {
                        require_non_empty(name, "--name")?;
                    }
                    if let Some(base_url) = base_url {
                        require_non_empty(base_url, "--base-url")?;
                    }
                    if let Some(seconds) = timeout_secs {
                        validate_captcha_timeout_secs(*seconds)?;
                    }
                    if let Some(json_body) = json_body {
                        require_non_empty(json_body, "--json-body")?;
                        // Do not consume stdin in local validation; the request
                        // builder checks it once before connecting.
                        if *clear_api_key && json_body.as_str() != "-" {
                            let body = read_json_object(json_body, "--json-body")?;
                            validate_captcha_service_clear_api_key_json(true, &body)?;
                        }
                    }
                }
                PluginTaskCaptchaServiceCommand::Delete { service_id } => {
                    require_non_empty(service_id, "service id")?;
                }
                PluginTaskCaptchaServiceCommand::Reorder { service_ids } => {
                    normalize_captcha_service_ids(service_ids)?;
                }
            },
        },
    }
    Ok(())
}

fn validate_task_schedule_flags(
    cron: Option<&str>,
    timezone: Option<&str>,
) -> Result<(), Failure> {
    if let Some(cron) = cron {
        require_non_empty(cron, "cron expression")?;
        if let Some(timezone) = timezone {
            require_non_empty(timezone, "timezone")?;
        }
    } else if timezone.is_some() {
        return Err(Failure::Usage("--timezone requires --cron".to_string()));
    }
    Ok(())
}

fn validate_task_create_fields(fields: &TaskCreateFields) -> Result<(), Failure> {
    if fields.json_body.is_none() {
        let script_id = fields.script_id.as_deref().ok_or_else(|| {
            Failure::Usage(
                "plugin tasks create requires --script-id (or --json-body)".to_string(),
            )
        })?;
        require_non_empty(script_id, "script id")?;
        let name = fields.name.as_deref().ok_or_else(|| {
            Failure::Usage("plugin tasks create requires --name (or --json-body)".to_string())
        })?;
        require_non_empty(name, "name")?;
    } else {
        if let Some(script_id) = &fields.script_id {
            require_non_empty(script_id, "script id")?;
        }
        if let Some(name) = &fields.name {
            require_non_empty(name, "name")?;
        }
    }
    validate_task_schedule_flags(fields.cron.as_deref(), fields.timezone.as_deref())?;
    if fields.secret_stdin.is_some() && fields.json_body.as_deref() == Some("-") {
        return Err(Failure::Usage(
            "--secret-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    if let Some(key) = &fields.secret_stdin {
        require_non_empty(key, "secret key")?;
    }
    for domain in &fields.domains {
        require_non_empty(domain, "domain")?;
    }
    for spec in &fields.values {
        parse_task_value_spec(spec)?;
    }
    for spec in &fields.secret_envs {
        parse_task_secret_env_spec(spec)?;
    }
    task_proxy_selection(fields.proxy_mode.as_deref(), fields.proxy_id.as_deref())?;
    Ok(())
}

fn validate_task_update_fields(fields: &TaskUpdateFields) -> Result<(), Failure> {
    validate_task_schedule_flags(fields.cron.as_deref(), fields.timezone.as_deref())?;
    if fields.secret_stdin.is_some() && fields.json_body.as_deref() == Some("-") {
        return Err(Failure::Usage(
            "--secret-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    if fields.clear_domains && !fields.domains.is_empty() {
        return Err(Failure::Usage(
            "--domain cannot be combined with --clear-domains".to_string(),
        ));
    }
    if fields.json_body.is_none() && !task_update_has_changes(fields) {
        return Err(Failure::Usage(
            "Provide at least one task change flag or --json-body".to_string(),
        ));
    }
    if let Some(name) = &fields.name {
        require_non_empty(name, "name")?;
    }
    if let Some(key) = &fields.secret_stdin {
        require_non_empty(key, "secret key")?;
    }
    for domain in &fields.domains {
        require_non_empty(domain, "domain")?;
    }
    for spec in &fields.values {
        parse_task_value_spec(spec)?;
    }
    for spec in &fields.secret_envs {
        parse_task_secret_env_spec(spec)?;
    }
    for key in &fields.clear_secrets {
        require_non_empty(key, "secret key")?;
    }
    task_proxy_selection(fields.proxy_mode.as_deref(), fields.proxy_id.as_deref())?;
    Ok(())
}

/// Build the `proxySelection` JSON body from `--proxy-mode` / `--proxy-id`.
///
/// `inherit|system|direct` take no id; `profile` requires a non-empty
/// `--proxy-id`; `--proxy-id` is only meaningful with `--proxy-mode profile`.
fn task_proxy_selection(
    proxy_mode: Option<&str>,
    proxy_id: Option<&str>,
) -> Result<Option<Value>, Failure> {
    let Some(raw_mode) = proxy_mode else {
        if proxy_id.is_some() {
            return Err(Failure::Usage(
                "--proxy-id requires --proxy-mode profile".to_string(),
            ));
        }
        return Ok(None);
    };
    let mode = raw_mode.trim().to_ascii_lowercase();
    if mode.is_empty() {
        return Err(Failure::Usage(
            "--proxy-mode must be one of inherit, system, direct or profile".to_string(),
        ));
    }
    if !matches!(mode.as_str(), "inherit" | "system" | "direct" | "profile") {
        return Err(Failure::Usage(format!(
            "Invalid --proxy-mode '{raw_mode}': expected inherit, system, direct or profile"
        )));
    }
    let trimmed_id = proxy_id.map(str::trim);
    if let Some(id) = trimmed_id {
        if id.is_empty() {
            return Err(Failure::Usage("--proxy-id must not be empty".to_string()));
        }
    }
    if mode == "profile" {
        let Some(id) = trimmed_id else {
            return Err(Failure::Usage(
                "--proxy-mode profile requires --proxy-id".to_string(),
            ));
        };
        return Ok(Some(json!({ "mode": "profile", "proxyId": id })));
    }
    if trimmed_id.is_some() {
        return Err(Failure::Usage(format!(
            "--proxy-id is only allowed with --proxy-mode profile (got '{mode}')"
        )));
    }
    Ok(Some(json!({ "mode": mode })))
}

fn run_plugin(cli: &Cli, command: &PluginCommand) -> Result<Value, Failure> {
    validate_plugin_command(command)?;
    if let PluginCommand::Tasks { command } = command {
        return run_plugin_tasks(cli, command);
    }
    let client = connect_with_timeout(cli, plugin_command_timeout(command, cli.timeout))?;
    match command {
        PluginCommand::List => Ok(client.request(Method::Get, "/v1/plugins", None)?.body),
        PluginCommand::Get { id } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/plugins/{}", encode_segment(id)),
                None,
            )?
            .body),
        PluginCommand::Install { spec, market_id } => {
            let body = json!({
                "spec": spec,
                "marketId": market_id,
            });
            Ok(client
                .request(Method::Post, "/v1/plugins/install", Some(&body))?
                .body)
        }
        PluginCommand::Reload { id } => {
            let body = json!({ "id": id });
            Ok(client
                .request(Method::Post, "/v1/plugins/reload", Some(&body))?
                .body)
        }
        PluginCommand::Update { id, check_only } => {
            let body = json!({ "id": id, "checkOnly": check_only });
            Ok(client
                .request(Method::Post, "/v1/plugins/update", Some(&body))?
                .body)
        }
        PluginCommand::Enable { id } => Ok(client
            .request(
                Method::Post,
                &format!("/v1/plugins/{}/enable", encode_segment(id)),
                Some(&json!({})),
            )?
            .body),
        PluginCommand::Disable { id } => Ok(client
            .request(
                Method::Post,
                &format!("/v1/plugins/{}/disable", encode_segment(id)),
                Some(&json!({})),
            )?
            .body),
        PluginCommand::Reorder { plugin_ids } => {
            let body = json!({ "pluginIds": plugin_ids });
            let response = client
                .request(Method::Put, "/v1/plugins/order", Some(&body))?
                .body;
            Ok(reorder_output(cli.json, response))
        }
        PluginCommand::Remove { id, purge_data } => Ok(client
            .request(
                Method::Delete,
                &format!(
                    "/v1/plugins/{}?purgeData={}",
                    encode_segment(id),
                    purge_data
                ),
                None,
            )?
            .body),
        PluginCommand::Options { id, set } => match set {
            Some(raw) => {
                let options = parse_json_object(raw, "--set")?;
                let body = json!({ "options": options });
                Ok(client
                    .request(
                        Method::Put,
                        &format!("/v1/plugins/{}/options", encode_segment(id)),
                        Some(&body),
                    )?
                    .body)
            }
            None => Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/plugins/{}/options", encode_segment(id)),
                    None,
                )?
                .body),
        },
        PluginCommand::Logs { limit } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/plugins/logs?limit={limit}"),
                None,
            )?
            .body),
        PluginCommand::ClearLogs => Ok(client
            .request(Method::Delete, "/v1/plugins/logs", None)?
            .body),
        PluginCommand::TestRuns {
            kind,
            target,
            model,
            failed,
            limit,
        } => {
            let mut query = vec![format!("limit={limit}")];
            if let Some(kind) = kind {
                query.push(format!("kind={}", encode_query(kind)));
            }
            if let Some(target) = target {
                query.push(format!("target={}", encode_query(target)));
            }
            if let Some(model) = model {
                query.push(format!("model={}", encode_query(model)));
            }
            if *failed {
                query.push("success=false".to_string());
            }
            Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/plugins/test-runs?{}", query.join("&")),
                    None,
                )?
                .body)
        }
        PluginCommand::Market {
            market_id,
            search,
            kind,
        } => Ok(client
            .request(
                Method::Get,
                &plugin_market_path(market_id.as_deref(), search.as_deref(), kind.as_deref()),
                None,
            )?
            .body),
        PluginCommand::Middleware => Ok(client
            .request(Method::Get, "/v1/plugins/middleware", None)?
            .body),
        PluginCommand::Providers => Ok(client
            .request(Method::Get, "/v1/plugins/providers", None)?
            .body),
        PluginCommand::ProviderOptions { provider, set } => match set {
            Some(raw) => {
                let options = parse_json_object(raw, "--set")?;
                let body = json!({ "options": options });
                Ok(client
                    .request(
                        Method::Put,
                        &format!("/v1/plugins/providers/{}/options", encode_segment(provider)),
                        Some(&body),
                    )?
                    .body)
            }
            None => Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/plugins/providers/{}/options", encode_segment(provider)),
                    None,
                )?
                .body),
        },
        PluginCommand::ProviderAutoCheckin { provider, enabled } => Ok(client
            .request(
                Method::Put,
                &format!(
                    "/v1/plugins/providers/{}/auto-checkin",
                    encode_segment(provider)
                ),
                Some(&json!({ "enabled": enabled })),
            )?
            .body),
        PluginCommand::ProviderTags {
            provider,
            tags,
            clear,
        } => {
            if !*clear && tags.is_empty() {
                return Err(Failure::Usage(
                    "plugin provider-tags requires at least one --tag or --clear".to_string(),
                ));
            }
            let body = json!({
                "tags": if *clear { Vec::<String>::new() } else { tags.to_vec() },
            });
            Ok(client
                .request(
                    Method::Put,
                    &format!("/v1/plugins/providers/{}/tags", encode_segment(provider)),
                    Some(&body),
                )?
                .body)
        }
        PluginCommand::ProviderAccountStrategy { provider, strategy } => {
            let provider = require_non_empty(provider, "provider")?;
            let strategy = require_non_empty(strategy, "strategy")?;
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/providers/{}/account-strategy",
                        encode_segment(provider)
                    ),
                    Some(&json!({ "strategy": strategy })),
                )?
                .body)
        }
        PluginCommand::ProviderProxy {
            provider,
            mode,
            proxy_id,
        } => {
            let provider = require_non_empty(provider, "provider")?;
            let body = plugin_proxy_body(mode, proxy_id.as_deref())?;
            Ok(client
                .request(
                    Method::Put,
                    &format!("/v1/plugins/providers/{}/proxy", encode_segment(provider)),
                    Some(&body),
                )?
                .body)
        }
        PluginCommand::ProviderOverrides {
            provider,
            json_body,
            clear,
        } => {
            let provider = require_non_empty(provider, "provider")?;
            let body = if *clear {
                json!({ "headerOverrides": [], "bodyOverrides": [] })
            } else {
                read_json_object_source(
                    json_body.as_deref().unwrap_or_default(),
                    "--json-body",
                )?
            };
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/providers/{}/overrides",
                        encode_segment(provider)
                    ),
                    Some(&body),
                )?
                .body)
        }
        PluginCommand::ProviderTransformOptions {
            provider,
            json_body,
            clear,
        } => {
            let provider = require_non_empty(provider, "provider")?;
            let body = if *clear {
                json!({})
            } else {
                read_json_object_source(
                    json_body.as_deref().unwrap_or_default(),
                    "--json-body",
                )?
            };
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/providers/{}/transform-options",
                        encode_segment(provider)
                    ),
                    Some(&body),
                )?
                .body)
        }
        PluginCommand::AccountProxy {
            provider,
            account,
            mode,
            proxy_id,
        } => {
            let provider = require_non_empty(provider, "provider")?;
            let account = require_non_empty(account, "account")?;
            let mut body = plugin_proxy_body(mode, proxy_id.as_deref())?;
            body["provider"] = json!(provider);
            body["account"] = json!(account);
            Ok(client
                .request(Method::Put, "/v1/plugins/accounts/proxy", Some(&body))?
                .body)
        }
        PluginCommand::AccountEnable {
            account,
            plugin_id,
            provider,
            display_name,
        } => {
            let body = plugin_account_enabled_body(
                account,
                plugin_id,
                true,
                provider.as_deref(),
                display_name.as_deref(),
            )?;
            Ok(client
                .request(Method::Put, "/v1/plugins/accounts/enabled", Some(&body))?
                .body)
        }
        PluginCommand::AccountDisable {
            account,
            plugin_id,
            provider,
            display_name,
        } => {
            let body = plugin_account_enabled_body(
                account,
                plugin_id,
                false,
                provider.as_deref(),
                display_name.as_deref(),
            )?;
            Ok(client
                .request(Method::Put, "/v1/plugins/accounts/enabled", Some(&body))?
                .body)
        }
        PluginCommand::AccountReorder {
            provider,
            plugin_id,
            account_keys,
        } => {
            let provider = require_non_empty(provider, "provider")?;
            let plugin_id = require_non_empty(plugin_id, "plugin id")?;
            let account_keys = normalized_non_empty_list(account_keys, "account key")?;
            let body = json!({
                "pluginId": plugin_id,
                "accountKeys": account_keys,
            });
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/providers/{}/accounts/order",
                        encode_segment(provider)
                    ),
                    Some(&body),
                )?
                .body)
        }
        PluginCommand::ChannelSort {
            mode,
            order,
            clear_order,
        } => {
            let body = plugin_sort_body(mode.as_deref(), order, *clear_order, "channel-sort")?;
            Ok(client
                .request(Method::Put, "/v1/plugins/channel-sort", Some(&body))?
                .body)
        }
        PluginCommand::PageSort {
            mode,
            order,
            clear_order,
        } => {
            let body = plugin_sort_body(mode.as_deref(), order, *clear_order, "page-sort")?;
            Ok(client
                .request(Method::Put, "/v1/plugins/page-sort", Some(&body))?
                .body)
        }
        PluginCommand::PagePolicy { command } => match command {
            PluginPagePolicyCommand::Get { plugin_id } => {
                let plugin_id = require_non_empty(plugin_id, "plugin id")?;
                Ok(client
                    .request(Method::Get, &plugin_page_policy_path(plugin_id), None)?
                    .body)
            }
            PluginPagePolicyCommand::Set {
                plugin_id,
                allow_external_csp,
                allow_same_origin,
            } => {
                let plugin_id = require_non_empty(plugin_id, "plugin id")?;
                let body = plugin_page_policy_body(*allow_external_csp, *allow_same_origin)?;
                Ok(client
                    .request(
                        Method::Put,
                        &plugin_page_policy_path(plugin_id),
                        Some(&body),
                    )?
                    .body)
            }
        },
        PluginCommand::Search { command } => run_plugin_search(&client, command),
        PluginCommand::Settings { fields } => {
            let patch = settings_patch(fields)?;
            if patch.as_object().is_some_and(|object| object.is_empty()) {
                Ok(client.request(Method::Get, "/v1/plugins/settings", None)?.body)
            } else {
                Ok(client
                    .request(Method::Put, "/v1/plugins/settings", Some(&patch))?
                    .body)
            }
        }
        PluginCommand::BunStatus => Ok(client.request(Method::Get, "/v1/plugins/bun", None)?.body),
        PluginCommand::BunEnsure => Ok(client
            .request(Method::Post, "/v1/plugins/bun/ensure", Some(&json!({})))?
            .body),
        PluginCommand::BunProbe { path } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/bun/probe",
                Some(&json!({ "path": path })),
            )?
            .body),
        PluginCommand::HostStatus => {
            Ok(client.request(Method::Get, "/v1/plugins/host", None)?.body)
        }
        PluginCommand::HostRestart => Ok(client
            .request(Method::Post, "/v1/plugins/host/restart", Some(&json!({})))?
            .body),
        PluginCommand::Pages => Ok(client
            .request(Method::Get, "/v1/plugins/pages", None)?
            .body),
        PluginCommand::Tools => Ok(client.request(Method::Get, "/v1/plugins/tools", None)?.body),
        PluginCommand::SyncToolsMcp => Ok(client
            .request(Method::Post, "/v1/plugins/tools/sync-mcp", Some(&json!({})))?
            .body),
        PluginCommand::Actions => Ok(client
            .request(Method::Get, "/v1/plugins/actions", None)?
            .body),
        PluginCommand::Panels => Ok(client
            .request(Method::Get, "/v1/plugins/panels", None)?
            .body),
        PluginCommand::Hooks => Ok(client.request(Method::Get, "/v1/plugins/hooks", None)?.body),
        PluginCommand::RefreshModels => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/providers/refresh-models",
                Some(&json!({})),
            )?
            .body),
        PluginCommand::LinkCli {
            provider,
            json_body,
        } => {
            let text = read_source(json_body)?;
            let input: Value = serde_json::from_str(&text).map_err(|error| {
                Failure::Usage(format!("--json-body is not valid JSON: {error}"))
            })?;
            if !input.is_object() {
                return Err(Failure::Usage(
                    "--json-body must contain a JSON object".to_string(),
                ));
            }
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/plugins/providers/{}/link-cli",
                        encode_segment(provider)
                    ),
                    Some(&input),
                )?
                .body)
        }
        PluginCommand::Accounts => Ok(client
            .request(Method::Get, "/v1/plugins/accounts", None)?
            .body),
        PluginCommand::AccountCheck {
            provider,
            account,
            proxy,
        } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/accounts/check",
                Some(&json!({
                    "provider": provider,
                    "account": account,
                    "proxy": proxy,
                })),
            )?
            .body),
        PluginCommand::AccountUsage {
            provider,
            account,
            proxy,
        } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/accounts/usage",
                Some(&json!({
                    "provider": provider,
                    "account": account,
                    "proxy": proxy,
                })),
            )?
            .body),
        PluginCommand::AccountCheckin {
            provider,
            account,
            proxy,
        } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/accounts/checkin",
                Some(&json!({
                    "provider": provider,
                    "account": account,
                    "proxy": proxy,
                })),
            )?
            .body),
        PluginCommand::Tasks { .. } => unreachable!("tasks are handled before connecting"),
        PluginCommand::ApiKeys { command } => run_plugin_api_keys(cli, &client, command),
        PluginCommand::Checkin { command } => run_plugin_checkin(&client, command),
        PluginCommand::RateLimit { command } => run_plugin_rate_limit(&client, command),
    }
}

/// One control API request for the scheduled-task namespace. Built before the
/// discovery file is read so flag, file and stdin usage errors stay local
/// (exit code 2) even when the desktop app is not running.
struct TaskRequest {
    method: Method,
    path: String,
    body: Option<Value>,
}

fn run_plugin_tasks(cli: &Cli, command: &PluginTasksCommand) -> Result<Value, Failure> {
    let request = build_task_request(command)?;
    let client = connect_with_timeout(cli, plugin_tasks_timeout(command, cli.timeout))?;
    let response = client
        .request(request.method, &request.path, request.body.as_ref())?
        .body;
    if let PluginTasksCommand::Scripts {
        command: PluginTaskScriptsCommand::Export {
            output: Some(output),
            ..
        },
    } = command
    {
        let output_path = require_non_empty(output, "output path")?;
        let content = response
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Failure::Failed(RemoteError {
                    code: "invalid_response".to_string(),
                    message: "Export response did not include script content".to_string(),
                    details: None,
                })
            })?;
        let bytes = content.len();
        std::fs::write(output_path, content)
            .map_err(|error| Failure::Usage(format!("Cannot write {output_path}: {error}")))?;
        if cli.json {
            return Ok(response);
        }
        return Ok(json!({ "exportedPath": output_path, "bytes": bytes }));
    }
    Ok(response)
}

fn build_task_request(command: &PluginTasksCommand) -> Result<TaskRequest, Failure> {
    let request = match command {
        PluginTasksCommand::List => TaskRequest {
            method: Method::Get,
            path: "/v1/plugins/tasks".to_string(),
            body: None,
        },
        PluginTasksCommand::Get { id } => TaskRequest {
            method: Method::Get,
            path: format!(
                "/v1/plugins/tasks/{}",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: None,
        },
        PluginTasksCommand::Create { fields } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks".to_string(),
            body: Some(task_create_body(fields)?),
        },
        PluginTasksCommand::Set { id, fields } => TaskRequest {
            method: Method::Patch,
            path: format!(
                "/v1/plugins/tasks/{}",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: Some(task_update_body(fields)?),
        },
        PluginTasksCommand::Delete { id } => TaskRequest {
            method: Method::Delete,
            path: format!(
                "/v1/plugins/tasks/{}",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: None,
        },
        PluginTasksCommand::Duplicate { id } => TaskRequest {
            method: Method::Post,
            path: format!(
                "/v1/plugins/tasks/{}/duplicate",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: Some(json!({})),
        },
        PluginTasksCommand::Run { id } => TaskRequest {
            method: Method::Post,
            path: format!(
                "/v1/plugins/tasks/{}/run",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: Some(json!({})),
        },
        PluginTasksCommand::Stop { id } => TaskRequest {
            method: Method::Post,
            path: format!(
                "/v1/plugins/tasks/{}/stop",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: Some(json!({})),
        },
        PluginTasksCommand::Action {
            id,
            action_id,
            json_body,
        } => TaskRequest {
            method: Method::Post,
            path: format!(
                "/v1/plugins/tasks/{}/action",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: Some(task_action_body(action_id, json_body.as_deref())?),
        },
        PluginTasksCommand::Runs { id, limit } => TaskRequest {
            method: Method::Get,
            path: format!(
                "/v1/plugins/tasks/{}/runs?limit={limit}",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: None,
        },
        PluginTasksCommand::RunsClear { id } => TaskRequest {
            method: Method::Delete,
            path: format!(
                "/v1/plugins/tasks/{}/runs",
                encode_segment(require_non_empty(id, "task id")?)
            ),
            body: None,
        },
        PluginTasksCommand::CronPreview {
            expr,
            count,
            timezone,
        } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/cron-preview".to_string(),
            body: Some(task_cron_preview_body(expr, *count, timezone.as_deref())?),
        },
        PluginTasksCommand::Scripts { command } => build_task_script_request(command)?,
        PluginTasksCommand::Notify { command } => build_task_notify_request(command)?,
        PluginTasksCommand::Captcha { command } => build_task_captcha_request(command)?,
    };
    Ok(request)
}

fn build_task_script_request(command: &PluginTaskScriptsCommand) -> Result<TaskRequest, Failure> {
    let request = match command {
        PluginTaskScriptsCommand::List => TaskRequest {
            method: Method::Get,
            path: "/v1/plugins/tasks/scripts".to_string(),
            body: None,
        },
        PluginTaskScriptsCommand::Get { id } => TaskRequest {
            method: Method::Get,
            path: format!(
                "/v1/plugins/tasks/scripts/{}",
                encode_segment(require_non_empty(id, "task script id")?)
            ),
            body: None,
        },
        PluginTaskScriptsCommand::Import { source } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/scripts/import".to_string(),
            body: Some(task_script_source_body(source)?),
        },
        PluginTaskScriptsCommand::Parse { source } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/scripts/parse".to_string(),
            body: Some(task_script_source_body(source)?),
        },
        PluginTaskScriptsCommand::Save { json_body } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/scripts".to_string(),
            body: Some(read_json_object(json_body, "--json-body")?),
        },
        PluginTaskScriptsCommand::Export { id, .. } => TaskRequest {
            method: Method::Get,
            path: format!(
                "/v1/plugins/tasks/scripts/{}/export",
                encode_segment(require_non_empty(id, "task script id")?)
            ),
            body: None,
        },
        PluginTaskScriptsCommand::Patch {
            id,
            enable,
            disable,
            notify_allowed,
        } => TaskRequest {
            method: Method::Patch,
            path: format!(
                "/v1/plugins/tasks/scripts/{}",
                encode_segment(require_non_empty(id, "task script id")?)
            ),
            body: Some(task_script_patch_body(*enable, *disable, *notify_allowed)?),
        },
        PluginTaskScriptsCommand::Delete { id } => TaskRequest {
            method: Method::Delete,
            path: format!(
                "/v1/plugins/tasks/scripts/{}",
                encode_segment(require_non_empty(id, "task script id")?)
            ),
            body: None,
        },
        PluginTaskScriptsCommand::Preview {
            script_id,
            file,
            json_body,
            action,
            values_json,
            source_task_id,
        } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/scripts/preview".to_string(),
            body: Some(task_script_preview_body(
                script_id.as_deref(),
                file.as_deref(),
                json_body.as_deref(),
                action.as_deref(),
                values_json.as_deref(),
                source_task_id.as_deref(),
            )?),
        },
    };
    Ok(request)
}

fn build_task_notify_request(command: &PluginTaskNotifyCommand) -> Result<TaskRequest, Failure> {
    let request = match command {
        PluginTaskNotifyCommand::Get => TaskRequest {
            method: Method::Get,
            path: "/v1/plugins/tasks/notify".to_string(),
            body: None,
        },
        PluginTaskNotifyCommand::Set {
            desktop_enabled,
            json_body,
        } => TaskRequest {
            method: Method::Put,
            path: "/v1/plugins/tasks/notify".to_string(),
            body: Some(task_notify_set_body(*desktop_enabled, json_body.as_deref())?),
        },
        PluginTaskNotifyCommand::Test {
            channel,
            channel_id,
            json_body,
        } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/notify/test".to_string(),
            body: Some(task_notify_test_body(
                channel,
                channel_id.as_deref(),
                json_body.as_deref(),
            )?),
        },
        PluginTaskNotifyCommand::Send {
            title,
            body,
            body_stdin,
            json_body,
        } => {
            let stdin_body = if *body_stdin {
                Some(normalize_notify_stdin_body(&read_stdin()?))
            } else {
                None
            };
            TaskRequest {
                method: Method::Post,
                path: "/v1/plugins/tasks/notify/send".to_string(),
                body: Some(task_notify_send_body(
                    title.as_deref(),
                    body.as_deref(),
                    stdin_body.as_deref(),
                    json_body.as_deref(),
                )?),
            }
        }
    };
    Ok(request)
}

fn build_task_captcha_request(command: &PluginTaskCaptchaCommand) -> Result<TaskRequest, Failure> {
    let request = match command {
        PluginTaskCaptchaCommand::Get => TaskRequest {
            method: Method::Get,
            path: "/v1/plugins/tasks/captcha".to_string(),
            body: None,
        },
        PluginTaskCaptchaCommand::Set {
            enabled,
            proxy_mode,
            proxy_profile_id,
            json_body,
        } => TaskRequest {
            method: Method::Put,
            path: "/v1/plugins/tasks/captcha".to_string(),
            body: Some(task_captcha_set_body(
                *enabled,
                *proxy_mode,
                proxy_profile_id.as_deref(),
                json_body.as_deref(),
            )?),
        },
        PluginTaskCaptchaCommand::Test {
            service_id,
            json_body,
        } => TaskRequest {
            method: Method::Post,
            path: "/v1/plugins/tasks/captcha/test".to_string(),
            body: Some(task_captcha_test_body(
                service_id.as_deref(),
                json_body.as_deref(),
            )?),
        },
        PluginTaskCaptchaCommand::Service { command } => match command {
            PluginTaskCaptchaServiceCommand::Add {
                preset,
                name,
                base_url,
                timeout_secs,
                enabled,
                api_key_env,
                api_key_stdin,
                json_body,
            } => {
                let api_key = read_captcha_key_source(api_key_env.as_deref(), *api_key_stdin)?;
                TaskRequest {
                    method: Method::Post,
                    path: "/v1/plugins/tasks/captcha/services".to_string(),
                    body: Some(task_captcha_service_body(
                        *preset,
                        name.as_deref(),
                        base_url.as_deref(),
                        *timeout_secs,
                        *enabled,
                        false,
                        api_key.as_deref(),
                        json_body.as_deref(),
                        false,
                    )?),
                }
            }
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
            } => {
                let id = require_non_empty(service_id, "service id")?;
                let api_key = read_captcha_key_source(api_key_env.as_deref(), *api_key_stdin)?;
                TaskRequest {
                    method: Method::Patch,
                    path: format!(
                        "/v1/plugins/tasks/captcha/services/{}",
                        encode_segment(id)
                    ),
                    body: Some(task_captcha_service_update_body(
                        *preset,
                        name.as_deref(),
                        base_url.as_deref(),
                        *timeout_secs,
                        *enabled,
                        *clear_api_key,
                        api_key.as_deref(),
                        json_body.as_deref(),
                    )?),
                }
            }
            PluginTaskCaptchaServiceCommand::Delete { service_id } => {
                let id = require_non_empty(service_id, "service id")?;
                TaskRequest {
                    method: Method::Delete,
                    path: format!(
                        "/v1/plugins/tasks/captcha/services/{}",
                        encode_segment(id)
                    ),
                    body: None,
                }
            }
            PluginTaskCaptchaServiceCommand::Reorder { service_ids } => {
                let ids = normalize_captcha_service_ids(service_ids)?;
                TaskRequest {
                    method: Method::Put,
                    path: "/v1/plugins/tasks/captcha/services/reorder".to_string(),
                    body: Some(json!({ "serviceIds": ids })),
                }
            }
        },
    };
    Ok(request)
}

/// Reads the CF auto-solve API key from `--api-key-env` or `--api-key-stdin`.
/// Plaintext keys are never accepted in argv.
fn read_captcha_key_source(
    api_key_env: Option<&str>,
    api_key_stdin: bool,
) -> Result<Option<String>, Failure> {
    if api_key_env.is_some() && api_key_stdin {
        return Err(Failure::Usage(
            "--api-key-env and --api-key-stdin cannot be combined".to_string(),
        ));
    }
    if let Some(env_name) = api_key_env {
        Ok(Some(read_captcha_env_key(env_name)?))
    } else if api_key_stdin {
        Ok(Some(read_secret_stdin()?))
    } else {
        Ok(None)
    }
}

/// Validates and trims a service id list for `captcha service reorder`.
fn normalize_captcha_service_ids(raw: &[String]) -> Result<Vec<String>, Failure> {
    if raw.is_empty() {
        return Err(Failure::Usage(
            "Provide at least one service id".to_string(),
        ));
    }
    let mut ids: Vec<String> = Vec::with_capacity(raw.len());
    for item in raw {
        let id = require_non_empty(item, "service id")?;
        if ids.iter().any(|existing| existing == id) {
            return Err(Failure::Usage(format!("Duplicate service id '{id}'")));
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// Reads the CF auto-solve API key from a named environment variable. The
/// variable name is validated, the value is trimmed and never echoed.
fn read_captcha_env_key(env_name: &str) -> Result<String, Failure> {
    let env_name = require_non_empty(env_name, "--api-key-env")?;
    let value = std::env::var(env_name).map_err(|_| {
        Failure::Usage(format!(
            "Environment variable '{env_name}' is not set or empty"
        ))
    })?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Failure::Usage(format!(
            "Environment variable '{env_name}' is not set or empty"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_captcha_timeout_secs(seconds: u32) -> Result<(), Failure> {
    if !(10..=180).contains(&seconds) {
        return Err(Failure::Usage(
            "--timeout-secs must be between 10 and 180".to_string(),
        ));
    }
    Ok(())
}

/// Validate the CF auto-solve proxy flags: `--proxy-profile-id` implies
/// `profile` when no mode is given, `profile` requires an id, and `inherit` /
/// `system` / `direct` reject a stray id.
fn validate_captcha_proxy_flags(
    proxy_mode: Option<TaskCaptchaProxyMode>,
    proxy_profile_id: Option<&str>,
) -> Result<(), Failure> {
    let profile_id = match proxy_profile_id {
        None => None,
        Some(raw) => Some(require_non_empty(raw, "--proxy-profile-id")?),
    };
    match proxy_mode {
        Some(TaskCaptchaProxyMode::Profile) => {
            if profile_id.is_none() {
                return Err(Failure::Usage(
                    "--proxy-mode profile requires --proxy-profile-id".to_string(),
                ));
            }
        }
        Some(TaskCaptchaProxyMode::Inherit)
        | Some(TaskCaptchaProxyMode::System)
        | Some(TaskCaptchaProxyMode::Direct) => {
            if profile_id.is_some() {
                return Err(Failure::Usage(
                    "--proxy-profile-id is only allowed with --proxy-mode profile".to_string(),
                ));
            }
        }
        None => {}
    }
    Ok(())
}

/// Build the `proxySelection` JSON object for `plugin tasks captcha set`.
fn captcha_proxy_selection(
    proxy_mode: Option<TaskCaptchaProxyMode>,
    proxy_profile_id: Option<&str>,
) -> Result<Option<Value>, Failure> {
    let profile_id = match proxy_profile_id {
        None => None,
        Some(raw) => Some(require_non_empty(raw, "--proxy-profile-id")?),
    };
    let mode = match (proxy_mode, profile_id.as_deref()) {
        (Some(mode), _) => Some(mode),
        (None, Some(_)) => Some(TaskCaptchaProxyMode::Profile),
        (None, None) => None,
    };
    let Some(mode) = mode else {
        return Ok(None);
    };
    validate_captcha_proxy_flags(Some(mode), profile_id.as_deref())?;
    let mut selection = serde_json::Map::new();
    selection.insert("mode".to_string(), json!(mode.as_api_str()));
    if mode == TaskCaptchaProxyMode::Profile {
        selection.insert("proxyId".to_string(), json!(profile_id));
    }
    Ok(Some(Value::Object(selection)))
}

/// Parses one `--value KEY=VALUE` flag. `VALUE` is parsed as JSON (number,
/// bool, array, object or null) and falls back to a plain string.
fn parse_task_value_spec(raw: &str) -> Result<(String, Value), Failure> {
    let Some((key, raw_value)) = raw.split_once('=') else {
        return Err(Failure::Usage(format!(
            "--value '{raw}' must be KEY=VALUE"
        )));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(Failure::Usage("--value key cannot be empty".to_string()));
    }
    let value = serde_json::from_str::<Value>(raw_value)
        .unwrap_or_else(|_| Value::String(raw_value.to_string()));
    Ok((key.to_string(), value))
}

/// Parses one `--secret-env KEY=ENV_VAR` flag and reads the plaintext value
/// from the named environment variable. Secrets never appear in argv.
fn parse_task_secret_env_spec(raw: &str) -> Result<(String, String), Failure> {
    let Some((key, env_name)) = raw.split_once('=') else {
        return Err(Failure::Usage(format!(
            "--secret-env '{raw}' must be KEY=ENV_VAR"
        )));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(Failure::Usage(
            "--secret-env key cannot be empty".to_string(),
        ));
    }
    let env_name = env_name.trim();
    if env_name.is_empty() {
        return Err(Failure::Usage(
            "--secret-env environment variable name cannot be empty".to_string(),
        ));
    }
    let value = std::env::var(env_name)
        .map_err(|_| Failure::Usage(format!("Environment variable '{env_name}' is not set")))?;
    if value.trim().is_empty() {
        return Err(Failure::Usage(format!(
            "Environment variable '{env_name}' is empty"
        )));
    }
    Ok((key.to_string(), value))
}

/// Trims trailing CR/LF from a secret read from stdin.
fn normalize_secret_stdin(raw: &str) -> String {
    raw.trim_end_matches(['\r', '\n']).to_string()
}

fn read_secret_stdin() -> Result<String, Failure> {
    let value = normalize_secret_stdin(&read_stdin()?);
    if value.is_empty() {
        return Err(Failure::Usage(
            "Secret read from stdin is empty".to_string(),
        ));
    }
    Ok(value)
}

fn task_body_object(body: &mut Value) -> &mut Map<String, Value> {
    body.as_object_mut().expect("task body is a JSON object")
}

fn task_object_slot<'a>(
    body: &'a mut Map<String, Value>,
    key: &str,
) -> &'a mut Map<String, Value> {
    if !body.get(key).is_some_and(Value::is_object) {
        body.insert(key.to_string(), Value::Object(Map::new()));
    }
    body.get_mut(key)
        .and_then(Value::as_object_mut)
        .expect("object slot was just inserted")
}

fn task_schedule_value(
    cron: Option<&str>,
    timezone: Option<&str>,
    interval: Option<u32>,
) -> Result<Option<Value>, Failure> {
    if let Some(expr) = cron {
        let expr = require_non_empty(expr, "cron expression")?;
        let mut schedule = Map::new();
        schedule.insert("kind".to_string(), json!("cron"));
        schedule.insert("expr".to_string(), json!(expr));
        if let Some(timezone) = timezone {
            let timezone = require_non_empty(timezone, "timezone")?;
            schedule.insert("timezone".to_string(), json!(timezone));
        }
        return Ok(Some(Value::Object(schedule)));
    }
    if timezone.is_some() {
        return Err(Failure::Usage("--timezone requires --cron".to_string()));
    }
    Ok(interval.map(|minutes| json!({ "kind": "interval", "minutes": minutes })))
}

fn task_domains_value(domains: &[String]) -> Result<Value, Failure> {
    let normalized = domains
        .iter()
        .map(|domain| require_non_empty(domain, "domain").map(str::to_string))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(normalized))
}

fn task_create_body(fields: &TaskCreateFields) -> Result<Value, Failure> {
    if fields.secret_stdin.is_some() && fields.json_body.as_deref() == Some("-") {
        return Err(Failure::Usage(
            "--secret-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    if fields.json_body.is_none() {
        let script_id = fields.script_id.as_deref().ok_or_else(|| {
            Failure::Usage(
                "plugin tasks create requires --script-id (or --json-body)".to_string(),
            )
        })?;
        require_non_empty(script_id, "script id")?;
        let name = fields.name.as_deref().ok_or_else(|| {
            Failure::Usage("plugin tasks create requires --name (or --json-body)".to_string())
        })?;
        require_non_empty(name, "name")?;
    }
    let schedule = task_schedule_value(
        fields.cron.as_deref(),
        fields.timezone.as_deref(),
        fields.interval,
    )?;
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    if let Some(script_id) = &fields.script_id {
        body["scriptId"] = json!(require_non_empty(script_id, "script id")?);
    }
    if let Some(name) = &fields.name {
        body["name"] = json!(require_non_empty(name, "name")?);
    }
    if let Some(description) = &fields.description {
        body["description"] = json!(description);
    }
    if let Some(schedule) = schedule {
        body["schedule"] = schedule;
    }
    if let Some(timeout_secs) = fields.timeout_secs {
        body["timeoutSecs"] = json!(timeout_secs);
    }
    if fields.disabled {
        body["enabled"] = json!(false);
    }
    if let Some(notify_allowed) = fields.notify_allowed {
        body["notifyAllowed"] = json!(notify_allowed);
    }
    if let Some(notify_on_failure) = fields.notify_on_failure {
        body["notifyOnFailure"] = json!(notify_on_failure);
    }
    if let Some(max_retries) = fields.max_retries {
        body["maxRetries"] = json!(max_retries);
    }
    if let Some(retry_delay_minutes) = fields.retry_delay_minutes {
        body["retryDelayMinutes"] = json!(retry_delay_minutes);
    }
    if let Some(jitter_minutes) = fields.jitter_minutes {
        body["jitterMinutes"] = json!(jitter_minutes);
    }
    if let Some(selection) =
        task_proxy_selection(fields.proxy_mode.as_deref(), fields.proxy_id.as_deref())?
    {
        body["proxySelection"] = selection;
    }
    if !fields.domains.is_empty() {
        body["domains"] = task_domains_value(&fields.domains)?;
    }
    for spec in &fields.values {
        let (key, value) = parse_task_value_spec(spec)?;
        task_object_slot(task_body_object(&mut body), "values").insert(key, value);
    }
    for spec in &fields.secret_envs {
        let (key, value) = parse_task_secret_env_spec(spec)?;
        task_object_slot(task_body_object(&mut body), "secrets").insert(key, json!(value));
    }
    if let Some(key) = &fields.secret_stdin {
        let key = require_non_empty(key, "secret key")?.to_string();
        let value = read_secret_stdin()?;
        task_object_slot(task_body_object(&mut body), "secrets").insert(key, json!(value));
    }
    Ok(body)
}

fn task_update_has_changes(fields: &TaskUpdateFields) -> bool {
    fields.enable
        || fields.disable
        || fields.cron.is_some()
        || fields.interval.is_some()
        || fields.timeout_secs.is_some()
        || fields.notify_allowed.is_some()
        || fields.notify_on_failure.is_some()
        || fields.max_retries.is_some()
        || fields.retry_delay_minutes.is_some()
        || fields.jitter_minutes.is_some()
        || fields.proxy_mode.is_some()
        || fields.proxy_id.is_some()
        || fields.name.is_some()
        || fields.description.is_some()
        || !fields.domains.is_empty()
        || fields.clear_domains
        || !fields.values.is_empty()
        || !fields.secret_envs.is_empty()
        || fields.secret_stdin.is_some()
        || !fields.clear_secrets.is_empty()
}

fn task_update_body(fields: &TaskUpdateFields) -> Result<Value, Failure> {
    if fields.secret_stdin.is_some() && fields.json_body.as_deref() == Some("-") {
        return Err(Failure::Usage(
            "--secret-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    if fields.clear_domains && !fields.domains.is_empty() {
        return Err(Failure::Usage(
            "--domain cannot be combined with --clear-domains".to_string(),
        ));
    }
    let schedule = task_schedule_value(
        fields.cron.as_deref(),
        fields.timezone.as_deref(),
        fields.interval,
    )?;
    if fields.json_body.is_none() && !task_update_has_changes(fields) {
        return Err(Failure::Usage(
            "Provide at least one task change flag or --json-body".to_string(),
        ));
    }
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    if fields.enable {
        body["enabled"] = json!(true);
    }
    if fields.disable {
        body["enabled"] = json!(false);
    }
    if let Some(schedule) = schedule {
        body["schedule"] = schedule;
    }
    if let Some(timeout_secs) = fields.timeout_secs {
        body["timeoutSecs"] = json!(timeout_secs);
    }
    if let Some(notify_allowed) = fields.notify_allowed {
        body["notifyAllowed"] = json!(notify_allowed);
    }
    if let Some(notify_on_failure) = fields.notify_on_failure {
        body["notifyOnFailure"] = json!(notify_on_failure);
    }
    if let Some(max_retries) = fields.max_retries {
        body["maxRetries"] = json!(max_retries);
    }
    if let Some(retry_delay_minutes) = fields.retry_delay_minutes {
        body["retryDelayMinutes"] = json!(retry_delay_minutes);
    }
    if let Some(jitter_minutes) = fields.jitter_minutes {
        body["jitterMinutes"] = json!(jitter_minutes);
    }
    if let Some(selection) =
        task_proxy_selection(fields.proxy_mode.as_deref(), fields.proxy_id.as_deref())?
    {
        body["proxySelection"] = selection;
    }
    if let Some(name) = &fields.name {
        body["name"] = json!(require_non_empty(name, "name")?);
    }
    if let Some(description) = &fields.description {
        body["description"] = json!(description);
    }
    if fields.clear_domains {
        body["domains"] = json!([]);
    } else if !fields.domains.is_empty() {
        body["domains"] = task_domains_value(&fields.domains)?;
    }
    for spec in &fields.values {
        let (key, value) = parse_task_value_spec(spec)?;
        task_object_slot(task_body_object(&mut body), "values").insert(key, value);
    }
    for spec in &fields.secret_envs {
        let (key, value) = parse_task_secret_env_spec(spec)?;
        task_object_slot(task_body_object(&mut body), "secrets").insert(key, json!(value));
    }
    if let Some(key) = &fields.secret_stdin {
        let key = require_non_empty(key, "secret key")?.to_string();
        let value = read_secret_stdin()?;
        task_object_slot(task_body_object(&mut body), "secrets").insert(key, json!(value));
    }
    if !fields.clear_secrets.is_empty() {
        let cleared = fields
            .clear_secrets
            .iter()
            .map(|key| require_non_empty(key, "secret key").map(str::to_string))
            .collect::<Result<Vec<_>, _>>()?;
        body["clearSecrets"] = json!(cleared);
    }
    Ok(body)
}

fn task_action_body(action_id: &str, json_body: Option<&str>) -> Result<Value, Failure> {
    let action_id = require_non_empty(action_id, "action id")?;
    let mut body = Map::new();
    body.insert("actionId".to_string(), json!(action_id));
    if let Some(source) = json_body {
        let draft = optional_json_object(Some(source))?;
        body.insert("draftValues".to_string(), draft);
    }
    Ok(Value::Object(body))
}

fn task_cron_preview_body(
    expr: &str,
    count: usize,
    timezone: Option<&str>,
) -> Result<Value, Failure> {
    let expr = require_non_empty(expr, "cron expression")?;
    let mut body = Map::new();
    body.insert("expr".to_string(), json!(expr));
    body.insert("count".to_string(), json!(count));
    if let Some(timezone) = timezone {
        let timezone = require_non_empty(timezone, "timezone")?;
        body.insert("timezone".to_string(), json!(timezone));
    }
    Ok(Value::Object(body))
}

fn task_script_source_body(source: &str) -> Result<Value, Failure> {
    require_non_empty(source, "source")?;
    let content = read_source(source)?;
    if content.trim().is_empty() {
        return Err(Failure::Usage(
            "Task script source cannot be empty".to_string(),
        ));
    }
    Ok(json!({ "rawScript": content }))
}

fn task_script_patch_body(
    enable: bool,
    disable: bool,
    notify_allowed: Option<bool>,
) -> Result<Value, Failure> {
    if enable && disable {
        return Err(Failure::Usage(
            "--enable and --disable cannot be combined".to_string(),
        ));
    }
    let mut body = Map::new();
    if enable {
        body.insert("enabled".to_string(), json!(true));
    }
    if disable {
        body.insert("enabled".to_string(), json!(false));
    }
    if let Some(notify_allowed) = notify_allowed {
        body.insert("notifyAllowed".to_string(), json!(notify_allowed));
    }
    if body.is_empty() {
        return Err(Failure::Usage(
            "Provide at least one of --enable, --disable or --notify-allowed".to_string(),
        ));
    }
    Ok(Value::Object(body))
}

fn task_script_preview_body(
    script_id: Option<&str>,
    file: Option<&str>,
    json_body: Option<&str>,
    action: Option<&str>,
    values_json: Option<&str>,
    source_task_id: Option<&str>,
) -> Result<Value, Failure> {
    let source_count = usize::from(script_id.is_some())
        + usize::from(file.is_some())
        + usize::from(json_body.is_some());
    if source_count != 1 {
        return Err(Failure::Usage(
            "Provide exactly one of --script-id, --file or --json-body".to_string(),
        ));
    }
    if values_json == Some("-") && (file == Some("-") || json_body == Some("-")) {
        return Err(Failure::Usage(
            "--values-json - cannot be combined with --file - or --json-body - (both read stdin)"
                .to_string(),
        ));
    }
    let mut body = if let Some(source) = json_body {
        optional_json_object(Some(source))?
    } else if let Some(file) = file {
        require_non_empty(file, "--file")?;
        let content = read_source(file)?;
        if content.trim().is_empty() {
            return Err(Failure::Usage(format!(
                "Task script source '{file}' cannot be empty"
            )));
        }
        json!({ "rawScript": content })
    } else {
        let script_id = require_non_empty(script_id.unwrap_or_default(), "task script id")?;
        json!({ "scriptId": script_id })
    };
    if let Some(action) = action {
        let action = require_non_empty(action, "action id")?;
        body["actionId"] = json!(action);
    }
    if let Some(source) = values_json {
        let values = read_json_object(source, "--values-json")?;
        body["values"] = values;
    }
    if let Some(source_task_id) = source_task_id {
        let source_task_id = require_non_empty(source_task_id, "source task id")?;
        body["sourceTaskId"] = json!(source_task_id);
    }
    Ok(body)
}

fn task_notify_set_body(
    desktop_enabled: Option<bool>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if desktop_enabled.is_none() && json_body.is_none() {
        return Err(Failure::Usage(
            "Provide at least one of --desktop-enabled or --json-body".to_string(),
        ));
    }
    let mut body = optional_json_object(json_body)?;
    if let Some(enabled) = desktop_enabled {
        task_object_slot(task_body_object(&mut body), "desktop")
            .insert("enabled".to_string(), json!(enabled));
    }
    Ok(body)
}

fn task_notify_test_body(
    channel: &str,
    channel_id: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    let channel = require_non_empty(channel, "channel")?;
    let mut body = Map::new();
    body.insert("channel".to_string(), json!(channel));
    if let Some(channel_id) = channel_id {
        body.insert(
            "channelId".to_string(),
            json!(require_non_empty(channel_id, "channel id")?),
        );
    }
    if let Some(source) = json_body {
        let draft_patch = optional_json_object(Some(source))?;
        body.insert("draftPatch".to_string(), draft_patch);
    }
    Ok(Value::Object(body))
}

/// Builds the `plugin tasks captcha set` body. `--json-body` is the base
/// object and explicit flags override its fields.
fn task_captcha_set_body(
    enabled: Option<bool>,
    proxy_mode: Option<TaskCaptchaProxyMode>,
    proxy_profile_id: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if enabled.is_none()
        && proxy_mode.is_none()
        && proxy_profile_id.is_none()
        && json_body.is_none()
    {
        return Err(Failure::Usage(
            "Provide at least one of --enabled, --proxy-mode, --proxy-profile-id or --json-body"
                .to_string(),
        ));
    }
    let mut body = optional_json_object(json_body)?;
    let object = task_body_object(&mut body);
    if let Some(enabled) = enabled {
        object.insert("enabled".to_string(), json!(enabled));
    }
    if let Some(selection) = captcha_proxy_selection(proxy_mode, proxy_profile_id)? {
        object.insert("proxySelection".to_string(), selection);
    }
    Ok(body)
}

/// Builds the `plugin tasks captcha test` body. `--json-body` is an optional
/// draft settings patch wrapped as `draftPatch`; `--service-id` selects the
/// stored service to test.
fn task_captcha_test_body(
    service_id: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    let mut body = Map::new();
    if let Some(service_id) = service_id {
        body.insert(
            "serviceId".to_string(),
            json!(require_non_empty(service_id, "--service-id")?),
        );
    }
    if let Some(source) = json_body {
        let draft_patch = read_json_object(source, "--json-body")?;
        body.insert("draftPatch".to_string(), draft_patch);
    }
    Ok(Value::Object(body))
}

/// Rejects `--clear-api-key` combined with a non-empty `apiKey` in `--json-body`
/// so a new key embedded in JSON is never silently discarded.
fn validate_captcha_service_clear_api_key_json(
    clear_api_key: bool,
    body: &Value,
) -> Result<(), Failure> {
    if !clear_api_key {
        return Ok(());
    }
    let has_non_empty_api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .is_some_and(|api_key| !api_key.trim().is_empty());
    if has_non_empty_api_key {
        return Err(Failure::Usage(
            "--clear-api-key cannot be combined with a non-empty apiKey in --json-body"
                .to_string(),
        ));
    }
    Ok(())
}

/// Builds a `captcha service add` / `update` body. `--json-body` is the base
/// object and explicit flags override its fields; `api_key` is already read
/// from an environment variable or stdin (never from argv).
#[allow(clippy::too_many_arguments)]
fn task_captcha_service_body(
    preset: Option<TaskCaptchaPreset>,
    name: Option<&str>,
    base_url: Option<&str>,
    timeout_secs: Option<u32>,
    enabled: Option<bool>,
    clear_api_key: bool,
    api_key: Option<&str>,
    json_body: Option<&str>,
    require_non_empty_body: bool,
) -> Result<Value, Failure> {
    let mut body = optional_json_object(json_body)?;
    validate_captcha_service_clear_api_key_json(clear_api_key, &body)?;
    let object = task_body_object(&mut body);
    if api_key.is_some() {
        if clear_api_key {
            return Err(Failure::Usage(
                "--clear-api-key cannot be combined with --api-key-env or --api-key-stdin"
                    .to_string(),
            ));
        }
        if object.get("clearApiKey").and_then(Value::as_bool) == Some(true) {
            return Err(Failure::Usage(
                "--json-body clearApiKey: true cannot be combined with --api-key-env or --api-key-stdin"
                    .to_string(),
            ));
        }
    }
    if let Some(preset) = preset {
        object.insert("preset".to_string(), json!(preset.as_api_str()));
    }
    if let Some(name) = name {
        object.insert(
            "name".to_string(),
            json!(require_non_empty(name, "--name")?),
        );
    }
    if let Some(base_url) = base_url {
        object.insert(
            "baseUrl".to_string(),
            json!(require_non_empty(base_url, "--base-url")?),
        );
    }
    if let Some(seconds) = timeout_secs {
        validate_captcha_timeout_secs(seconds)?;
        object.insert("timeoutSecs".to_string(), json!(seconds));
    }
    if let Some(enabled) = enabled {
        object.insert("enabled".to_string(), json!(enabled));
    }
    if clear_api_key {
        object.insert("clearApiKey".to_string(), json!(true));
    }
    if let Some(api_key) = api_key {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Err(Failure::Usage(
                "The CF auto-solve API key cannot be empty".to_string(),
            ));
        }
        object.insert("apiKey".to_string(), json!(trimmed));
    }
    if require_non_empty_body && object.is_empty() {
        return Err(Failure::Usage(
            "Provide at least one service field flag or --json-body".to_string(),
        ));
    }
    Ok(body)
}

/// Builds a `captcha service update` body. Update requires a non-empty result.
#[allow(clippy::too_many_arguments)]
fn task_captcha_service_update_body(
    preset: Option<TaskCaptchaPreset>,
    name: Option<&str>,
    base_url: Option<&str>,
    timeout_secs: Option<u32>,
    enabled: Option<bool>,
    clear_api_key: bool,
    api_key: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    task_captcha_service_body(
        preset,
        name,
        base_url,
        timeout_secs,
        enabled,
        clear_api_key,
        api_key,
        json_body,
        true,
    )
}

/// Trims trailing CR/LF from a notification body read from stdin while
/// keeping internal line breaks intact.
fn normalize_notify_stdin_body(raw: &str) -> String {
    raw.trim_end_matches(['\r', '\n']).to_string()
}

/// Builds the `plugin tasks notify send` body. `--json-body` is the base
/// object and explicit flags override its `title` / `body` fields.
fn task_notify_send_body(
    title: Option<&str>,
    body: Option<&str>,
    body_stdin: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if body.is_some() && body_stdin.is_some() {
        return Err(Failure::Usage(
            "--body and --body-stdin cannot be combined".to_string(),
        ));
    }
    if body_stdin.is_some() && json_body == Some("-") {
        return Err(Failure::Usage(
            "--body-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    if json_body.is_none() && title.is_none() && body.is_none() && body_stdin.is_none() {
        return Err(Failure::Usage(
            "Provide --title, --body, --body-stdin or --json-body".to_string(),
        ));
    }
    let mut payload = optional_json_object(json_body)?;
    if let Some(title) = title {
        payload["title"] = json!(title);
    }
    if let Some(body) = body.or(body_stdin) {
        payload["body"] = json!(body);
    }
    let has_title = payload
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let has_body = payload
        .get("body")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    if !has_title && !has_body {
        return Err(Failure::Usage(
            "Notification title and body cannot both be empty".to_string(),
        ));
    }
    Ok(payload)
}

/// Builds `{ "mode": "...", "proxyId"?: "..." }` for the provider/account
/// proxy routes. `proxyId` is only sent when the caller passed `--proxy-id`.
fn plugin_proxy_body(mode: &str, proxy_id: Option<&str>) -> Result<Value, Failure> {
    let mode = require_non_empty(mode, "proxy mode")?;
    let mut body = Map::new();
    body.insert("mode".to_string(), json!(mode));
    if let Some(proxy_id) = proxy_id {
        body.insert("proxyId".to_string(), json!(proxy_id));
    }
    Ok(Value::Object(body))
}

fn plugin_account_enabled_body(
    account: &str,
    plugin_id: &str,
    enabled: bool,
    provider: Option<&str>,
    display_name: Option<&str>,
) -> Result<Value, Failure> {
    let account = require_non_empty(account, "account")?;
    let plugin_id = require_non_empty(plugin_id, "plugin id")?;
    let mut body = Map::new();
    body.insert("account".to_string(), json!(account));
    body.insert("pluginId".to_string(), json!(plugin_id));
    body.insert("enabled".to_string(), json!(enabled));
    if let Some(provider) = provider {
        body.insert("provider".to_string(), json!(provider));
    }
    if let Some(display_name) = display_name {
        body.insert("displayName".to_string(), json!(display_name));
    }
    Ok(Value::Object(body))
}

/// Builds the partial update body for `plugin channel-sort` / `page-sort`.
/// `--clear-order` sends an empty array so the server clears the custom order.
fn plugin_sort_body(
    mode: Option<&str>,
    order: &[String],
    clear_order: bool,
    command: &str,
) -> Result<Value, Failure> {
    let mut body = Map::new();
    if let Some(mode) = mode {
        let mode = require_non_empty(mode, "sort mode")?;
        body.insert("sortMode".to_string(), json!(mode));
    }
    if clear_order {
        body.insert("order".to_string(), json!([]));
    } else if !order.is_empty() {
        body.insert("order".to_string(), json!(order));
    }
    if body.is_empty() {
        return Err(Failure::Usage(format!(
            "plugin {command} needs --mode, --order or --clear-order"
        )));
    }
    Ok(Value::Object(body))
}

fn plugin_page_policy_path(plugin_id: &str) -> String {
    format!("/v1/plugins/{}/page-policy", encode_segment(plugin_id))
}

fn plugin_market_path(
    market_id: Option<&str>,
    search: Option<&str>,
    kind: Option<&str>,
) -> String {
    let mut params = Vec::new();
    for (key, value) in [
        ("marketId", market_id),
        ("search", search),
        ("kind", kind),
    ] {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            params.push(format!("{key}={}", encode_query(value)));
        }
    }
    if params.is_empty() {
        "/v1/plugins/market".to_string()
    } else {
        format!("/v1/plugins/market?{}", params.join("&"))
    }
}

/// Builds the partial update body for `plugin page-policy set`: only the
/// switches explicitly passed on the command line are sent.
fn plugin_page_policy_body(
    allow_external_csp: Option<bool>,
    allow_same_origin: Option<bool>,
) -> Result<Value, Failure> {
    let mut body = Map::new();
    if let Some(allow) = allow_external_csp {
        body.insert("allowExternalCsp".to_string(), json!(allow));
    }
    if let Some(allow) = allow_same_origin {
        body.insert("allowSameOrigin".to_string(), json!(allow));
    }
    if body.is_empty() {
        return Err(Failure::Usage(
            "plugin page-policy set needs --allow-external-csp or --allow-same-origin".to_string(),
        ));
    }
    Ok(Value::Object(body))
}

/// `aitoolbox plugin search ...`: search aggregation configuration, cache and
/// read-only query/fetch probes. Writes go through the control API approval
/// gate; query/fetch are L0 and never touch persisted config.
fn run_plugin_search(client: &Client, command: &PluginSearchCommand) -> Result<Value, Failure> {
    match command {
        PluginSearchCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/search", None)?
            .body),
        PluginSearchCommand::Config { fields } => match search_config_patch(fields)? {
            Some(body) => Ok(client
                .request(Method::Put, "/v1/plugins/search/config", Some(&body))?
                .body),
            None => Ok(client
                .request(Method::Get, "/v1/plugins/search/config", None)?
                .body),
        },
        PluginSearchCommand::Source {
            source_key,
            enabled,
            fallback_only,
            order,
            timeout_secs,
            modes,
            clear_modes,
            json_body,
        } => {
            let source_key = require_non_empty(source_key, "source key")?;
            let body = search_source_patch(
                *enabled,
                *fallback_only,
                *order,
                *timeout_secs,
                modes,
                *clear_modes,
                json_body.as_deref(),
            )?;
            Ok(client
                .request(
                    Method::Put,
                    &search_source_path(source_key),
                    Some(&body),
                )?
                .body)
        }
        PluginSearchCommand::ClearCache => Ok(client
            .request(Method::Delete, "/v1/plugins/search/cache", Some(&json!({})))?
            .body),
        PluginSearchCommand::Query {
            queries,
            mode,
            channels,
            limit,
            no_cache,
        } => {
            let body = search_query_body(
                queries,
                mode.as_deref(),
                channels,
                *limit,
                *no_cache,
            )?;
            Ok(client
                .request(Method::Post, "/v1/plugins/search/query", Some(&body))?
                .body)
        }
        PluginSearchCommand::Fetch { urls, channels } => {
            let body = search_fetch_body(urls, channels)?;
            Ok(client
                .request(Method::Post, "/v1/plugins/search/fetch", Some(&body))?
                .body)
        }
    }
}

fn search_source_path(source_key: &str) -> String {
    format!(
        "/v1/plugins/search/sources/{}",
        encode_segment(source_key)
    )
}

fn run_plugin_rate_limit(
    client: &Client,
    command: &PluginRateLimitCommand,
) -> Result<Value, Failure> {
    match command {
        PluginRateLimitCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/rate-limits", None)?
            .body),
        PluginRateLimitCommand::Get { channel_id } => {
            let channel_id = require_non_empty(channel_id, "channel id")?;
            Ok(client
                .request(Method::Get, &rate_limit_channel_path(channel_id), None)?
                .body)
        }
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
        } => {
            let channel_id = require_non_empty(channel_id, "channel id")?;
            let body = rate_limit_set_body(
                *clear,
                scope.as_deref(),
                window_mode.as_deref(),
                *rpm,
                *rph,
                *rpd,
                *tpm,
                *max_concurrent,
                *queue_size,
                *queue_timeout_ms,
                model_rules_json.as_deref(),
            )?;
            Ok(client
                .request(
                    Method::Put,
                    &rate_limit_channel_path(channel_id),
                    Some(&body),
                )?
                .body)
        }
        PluginRateLimitCommand::Reset { channel_id, subject } => {
            let channel_id = require_non_empty(channel_id, "channel id")?;
            let body = match subject {
                Some(subject) => {
                    let subject = require_non_empty(subject, "subject key")?;
                    json!({ "subjectKey": subject })
                }
                None => json!({}),
            };
            Ok(client
                .request(
                    Method::Post,
                    &format!("{}/reset", rate_limit_channel_path(channel_id)),
                    Some(&body),
                )?
                .body)
        }
    }
}

fn rate_limit_channel_path(channel_id: &str) -> String {
    format!("/v1/plugins/rate-limits/{}", encode_segment(channel_id))
}

#[allow(clippy::too_many_arguments)]
fn rate_limit_set_body(
    clear: bool,
    scope: Option<&str>,
    window_mode: Option<&str>,
    rpm: Option<u64>,
    rph: Option<u64>,
    rpd: Option<u64>,
    tpm: Option<u64>,
    max_concurrent: Option<u32>,
    queue_size: Option<u32>,
    queue_timeout_ms: Option<u64>,
    model_rules_json: Option<&str>,
) -> Result<Value, Failure> {
    if clear {
        return Ok(Value::Null);
    }
    let mut body = Map::new();
    if let Some(scope) = scope {
        body.insert("scope".to_string(), json!(scope.trim()));
    }
    if let Some(window_mode) = window_mode {
        body.insert("windowMode".to_string(), json!(window_mode.trim()));
    }
    if let Some(rpm) = rpm {
        body.insert("rpm".to_string(), json!(rpm));
    }
    if let Some(rph) = rph {
        body.insert("rph".to_string(), json!(rph));
    }
    if let Some(rpd) = rpd {
        body.insert("rpd".to_string(), json!(rpd));
    }
    if let Some(tpm) = tpm {
        body.insert("tpm".to_string(), json!(tpm));
    }
    if let Some(max_concurrent) = max_concurrent {
        body.insert("maxConcurrent".to_string(), json!(max_concurrent));
    }
    if let Some(queue_size) = queue_size {
        body.insert("queueSize".to_string(), json!(queue_size));
    }
    if let Some(queue_timeout_ms) = queue_timeout_ms {
        body.insert("queueTimeoutMs".to_string(), json!(queue_timeout_ms));
    }
    if let Some(raw) = model_rules_json {
        body.insert("modelRules".to_string(), parse_model_rules_json(raw)?);
    }
    Ok(Value::Object(body))
}

/// Parse `--model-rules-json` as a JSON array of per-model rule objects.
fn parse_model_rules_json(raw: &str) -> Result<Value, Failure> {
    if raw.trim().is_empty() {
        return Err(Failure::Usage(
            "--model-rules-json must not be empty".to_string(),
        ));
    }
    let value: Value = serde_json::from_str(raw)
        .map_err(|error| Failure::Usage(format!("--model-rules-json is not valid JSON: {error}")))?;
    if !value.is_array() {
        return Err(Failure::Usage(
            "--model-rules-json must be a JSON array".to_string(),
        ));
    }
    Ok(value)
}

/// Builds the partial `PluginSearchConfig` patch. `None` means no flag and no
/// `--json-body`: the caller reads the config instead of writing.
fn search_config_patch(fields: &PluginSearchConfigFields) -> Result<Option<Value>, Failure> {
    if let Some(source) = &fields.json_body {
        let text = read_source(source)?;
        return Ok(Some(parse_json_object(&text, "--json-body")?));
    }
    let mut patch = Map::new();
    if let Some(mode) = &fields.default_mode {
        patch.insert("defaultMode".to_string(), json!(mode));
    }
    if let Some(limit) = fields.default_limit {
        patch.insert("defaultLimit".to_string(), json!(limit));
    }
    if let Some(limit) = fields.fast_limit {
        patch.insert("fastLimit".to_string(), json!(limit));
    }
    if let Some(secs) = fields.fast_timeout_secs {
        patch.insert("fastTimeoutSecs".to_string(), json!(secs));
    }
    if let Some(enabled) = fields.cache_enabled {
        patch.insert("cacheEnabled".to_string(), json!(enabled));
    }
    if let Some(secs) = fields.cache_ttl_secs {
        patch.insert("cacheTtlSecs".to_string(), json!(secs));
    }
    if let Some(entries) = fields.cache_max_entries {
        patch.insert("cacheMaxEntries".to_string(), json!(entries));
    }
    if let Some(chars) = fields.mcp_max_response_chars {
        patch.insert("mcpMaxResponseChars".to_string(), json!(chars));
    }
    if let Some(chars) = fields.mcp_max_content_chars {
        patch.insert("mcpMaxContentChars".to_string(), json!(chars));
    }
    if let Some(chars) = fields.mcp_max_fetch_content_chars {
        patch.insert("mcpMaxFetchContentChars".to_string(), json!(chars));
    }
    if let Some(queries) = fields.mcp_max_queries {
        patch.insert("mcpMaxQueries".to_string(), json!(queries));
    }
    if let Some(limit) = fields.mcp_default_limit {
        patch.insert("mcpDefaultLimit".to_string(), json!(limit));
    }
    if fields.clear_fetch_order {
        patch.insert("fetchOrder".to_string(), json!([]));
    } else if !fields.fetch_order.is_empty() {
        patch.insert("fetchOrder".to_string(), json!(fields.fetch_order));
    }
    if patch.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(patch)))
    }
}

fn search_source_patch(
    enabled: Option<bool>,
    fallback_only: Option<bool>,
    order: Option<usize>,
    timeout_secs: Option<u64>,
    modes: &[String],
    clear_modes: bool,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if let Some(source) = json_body {
        let text = read_source(source)?;
        return parse_json_object(&text, "--json-body");
    }
    let mut patch = Map::new();
    if let Some(enabled) = enabled {
        patch.insert("enabled".to_string(), json!(enabled));
    }
    if let Some(fallback_only) = fallback_only {
        patch.insert("fallbackOnly".to_string(), json!(fallback_only));
    }
    if let Some(order) = order {
        patch.insert("order".to_string(), json!(order));
    }
    if let Some(secs) = timeout_secs {
        patch.insert("timeoutSecs".to_string(), json!(secs));
    }
    if clear_modes {
        patch.insert("modes".to_string(), json!([]));
    } else if !modes.is_empty() {
        patch.insert("modes".to_string(), json!(modes));
    }
    if patch.is_empty() {
        return Err(Failure::Usage(
            "plugin search source needs at least one change flag or --json-body".to_string(),
        ));
    }
    Ok(Value::Object(patch))
}

fn search_query_body(
    queries: &[String],
    mode: Option<&str>,
    channels: &[String],
    limit: Option<usize>,
    no_cache: bool,
) -> Result<Value, Failure> {
    let queries = normalized_non_empty_list(queries, "search query")?;
    if queries.is_empty() {
        return Err(Failure::Usage(
            "plugin search query requires at least one query".to_string(),
        ));
    }
    let mut body = Map::new();
    body.insert("queries".to_string(), json!(queries));
    if let Some(mode) = mode {
        let mode = require_non_empty(mode, "mode")?;
        body.insert("mode".to_string(), json!(mode));
    }
    if !channels.is_empty() {
        let channels = normalized_non_empty_list(channels, "channel")?;
        body.insert("channels".to_string(), json!(channels));
    }
    if let Some(limit) = limit {
        body.insert("limit".to_string(), json!(limit));
    }
    if no_cache {
        body.insert("noCache".to_string(), json!(true));
    }
    Ok(Value::Object(body))
}

fn search_fetch_body(urls: &[String], channels: &[String]) -> Result<Value, Failure> {
    let urls = normalized_non_empty_list(urls, "URL")?;
    if urls.is_empty() {
        return Err(Failure::Usage(
            "plugin search fetch requires at least one URL".to_string(),
        ));
    }
    let mut body = Map::new();
    body.insert("urls".to_string(), json!(urls));
    if !channels.is_empty() {
        let channels = normalized_non_empty_list(channels, "channel")?;
        body.insert("channels".to_string(), json!(channels));
    }
    Ok(Value::Object(body))
}

/// `aitoolbox plugin api-keys ...`: gateway API key CRUD, the auth switch and
/// per-key usage. The server never returns a plaintext secret, so creation and
/// rotation only show the masked view plus a pointer to the desktop workspace.
fn run_plugin_api_keys(
    cli: &Cli,
    client: &Client,
    command: &PluginApiKeysCommand,
) -> Result<Value, Failure> {
    match command {
        PluginApiKeysCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/api-keys", None)?
            .body),
        PluginApiKeysCommand::Get { id } => {
            Ok(client.request(Method::Get, &api_key_path(id), None)?.body)
        }
        PluginApiKeysCommand::Auth { enabled } => Ok(client
            .request(
                Method::Put,
                "/v1/plugins/api-keys/auth",
                Some(&json!({ "enabled": enabled })),
            )?
            .body),
        PluginApiKeysCommand::Network {
            allow_remote,
            allow_ips,
            clear_ips,
        } => {
            let body = api_key_network_body(*allow_remote, allow_ips, *clear_ips)?;
            Ok(client
                .request(
                    Method::Put,
                    "/v1/plugins/api-keys/network",
                    Some(&body),
                )?
                .body)
        }
        PluginApiKeysCommand::Create {
            name,
            remark,
            channels,
            channel_scope,
            tools,
            tool_scope,
            allow_ips,
            disabled,
            max_total_cost_usd,
            max_total_requests,
            expires_at,
            allowed_models,
            window_mode,
            rpm,
            rph,
            rpd,
            tpm,
            max_concurrent,
            queue_size,
            queue_timeout_ms,
        } => {
            let limits = ApiKeyLimitArgs {
                max_total_cost_usd: max_total_cost_usd.as_deref(),
                max_total_requests: *max_total_requests,
                window_mode: window_mode.as_deref(),
                rpm: *rpm,
                rph: *rph,
                rpd: *rpd,
                tpm: *tpm,
                max_concurrent: *max_concurrent,
                queue_size: *queue_size,
                queue_timeout_ms: *queue_timeout_ms,
            };
            let access = ApiKeyAccessArgs {
                expires_at: expires_at.as_deref(),
                allowed_models,
                clear_expires_at: false,
                clear_allowed_models: false,
            };
            let body = api_key_create_body_with_access(
                name,
                remark.as_deref(),
                *channel_scope,
                channels,
                *tool_scope,
                tools,
                allow_ips,
                *disabled,
                &limits,
                &access,
            );
            let response = client
                .request(Method::Post, "/v1/plugins/api-keys", Some(&body))?
                .body;
            Ok(api_key_secret_output(cli.json, response))
        }
        PluginApiKeysCommand::Update {
            id,
            name,
            remark,
            channels,
            channel_scope,
            clear_channels,
            tools,
            tool_scope,
            clear_tools,
            allow_ips,
            clear_ips,
            max_total_cost_usd,
            clear_max_total_cost_usd,
            max_total_requests,
            clear_max_total_requests,
            expires_at,
            clear_expires_at,
            allowed_models,
            clear_allowed_models,
            window_mode,
            rpm,
            rph,
            rpd,
            tpm,
            max_concurrent,
            queue_size,
            queue_timeout_ms,
            clear_rate_limit,
        } => {
            let limits = ApiKeyLimitArgs {
                max_total_cost_usd: max_total_cost_usd.as_deref(),
                max_total_requests: *max_total_requests,
                window_mode: window_mode.as_deref(),
                rpm: *rpm,
                rph: *rph,
                rpd: *rpd,
                tpm: *tpm,
                max_concurrent: *max_concurrent,
                queue_size: *queue_size,
                queue_timeout_ms: *queue_timeout_ms,
            };
            let access = ApiKeyAccessArgs {
                expires_at: expires_at.as_deref(),
                allowed_models,
                clear_expires_at: *clear_expires_at,
                clear_allowed_models: *clear_allowed_models,
            };
            let body = api_key_update_body_with_access(
                name.as_deref(),
                remark.as_deref(),
                *channel_scope,
                channels,
                *clear_channels,
                *tool_scope,
                tools,
                *clear_tools,
                allow_ips,
                *clear_ips,
                &limits,
                *clear_max_total_cost_usd,
                *clear_max_total_requests,
                *clear_rate_limit,
                &access,
            )?;
            Ok(client
                .request(Method::Put, &api_key_path(id), Some(&body))?
                .body)
        }
        PluginApiKeysCommand::Enable { id } => Ok(client
            .request(
                Method::Put,
                &format!("{}/enabled", api_key_path(id)),
                Some(&json!({ "enabled": true })),
            )?
            .body),
        PluginApiKeysCommand::Disable { id } => Ok(client
            .request(
                Method::Put,
                &format!("{}/enabled", api_key_path(id)),
                Some(&json!({ "enabled": false })),
            )?
            .body),
        PluginApiKeysCommand::Rotate { id } => {
            let response = client
                .request(
                    Method::Post,
                    &format!("{}/rotate", api_key_path(id)),
                    Some(&json!({})),
                )?
                .body;
            Ok(api_key_secret_output(cli.json, response))
        }
        PluginApiKeysCommand::Delete { id } => {
            Ok(client.request(Method::Delete, &api_key_path(id), None)?.body)
        }
        PluginApiKeysCommand::Usage { id, range } => Ok(client
            .request(
                Method::Get,
                &format!(
                    "{}/usage?range={}",
                    api_key_path(id),
                    encode_query(range.trim())
                ),
                None,
            )?
            .body),
        PluginApiKeysCommand::LimitStatus { id } => Ok(client
            .request(
                Method::Get,
                &format!("{}/rate-limit", api_key_path(id)),
                None,
            )?
            .body),
        PluginApiKeysCommand::ResetRateLimit { id } => Ok(client
            .request(
                Method::Post,
                &format!("{}/rate-limit/reset", api_key_path(id)),
                Some(&json!({})),
            )?
            .body),
        PluginApiKeysCommand::IpBans { command } => match command {
            PluginApiKeyIpBansCommand::List => Ok(client
                .request(Method::Get, "/v1/plugins/api-keys/ip-bans", None)?
                .body),
            PluginApiKeyIpBansCommand::Policy {
                enabled,
                threshold,
                window_secs,
                ban_minutes,
                exempt_loopback,
                json_body,
                ..
            } => {
                let body = api_key_ip_ban_policy_body(
                    *enabled,
                    *threshold,
                    *window_secs,
                    *ban_minutes,
                    *exempt_loopback,
                    json_body.as_deref(),
                )?;
                Ok(client
                    .request(
                        Method::Put,
                        "/v1/plugins/api-keys/ip-bans/policy",
                        Some(&body),
                    )?
                    .body)
            }
            PluginApiKeyIpBansCommand::Ban {
                ip,
                duration_minutes,
                permanent,
                reason,
                ..
            } => {
                let body = api_key_ip_ban_body(
                    ip,
                    *duration_minutes,
                    *permanent,
                    reason.as_deref(),
                )?;
                Ok(client
                    .request(
                        Method::Post,
                        "/v1/plugins/api-keys/ip-bans",
                        Some(&body),
                    )?
                    .body)
            }
            PluginApiKeyIpBansCommand::Unban { ip, .. } => {
                let body = api_key_ip_ban_delete_body(ip)?;
                Ok(client
                    .request(
                        Method::Delete,
                        "/v1/plugins/api-keys/ip-bans",
                        Some(&body),
                    )?
                    .body)
            }
            PluginApiKeyIpBansCommand::Clear { .. } => Ok(client
                .request(
                    Method::Delete,
                    "/v1/plugins/api-keys/ip-bans",
                    Some(&json!({ "all": true })),
                )?
                .body),
        },
    }
}

fn api_key_path(id: &str) -> String {
    format!("/v1/plugins/api-keys/{}", encode_segment(id))
}

/// Rate limit and all-time quota flags shared by `create` and `update`.
#[derive(Default)]
struct ApiKeyLimitArgs<'a> {
    max_total_cost_usd: Option<&'a str>,
    max_total_requests: Option<u64>,
    window_mode: Option<&'a str>,
    rpm: Option<u64>,
    rph: Option<u64>,
    rpd: Option<u64>,
    tpm: Option<u64>,
    max_concurrent: Option<u32>,
    queue_size: Option<u32>,
    queue_timeout_ms: Option<u64>,
}

/// Expiration and model allowlist flags shared by `create` and `update`.
#[derive(Default)]
struct ApiKeyAccessArgs<'a> {
    expires_at: Option<&'a str>,
    allowed_models: &'a [String],
    clear_expires_at: bool,
    clear_allowed_models: bool,
}

/// Maps the expiration and model allowlist flags onto `expiresAt` and
/// `allowedModels`. Clear flags send `""` and `[]`, which the backend treats
/// as "clear"; omitted flags send nothing so updates keep the stored values.
fn apply_api_key_access_fields(body: &mut Map<String, Value>, access: &ApiKeyAccessArgs<'_>) {
    if access.clear_expires_at {
        body.insert("expiresAt".to_string(), json!(""));
    } else if let Some(expires_at) = access.expires_at {
        body.insert("expiresAt".to_string(), json!(expires_at.trim()));
    }
    if access.clear_allowed_models {
        body.insert("allowedModels".to_string(), json!([]));
    } else if !access.allowed_models.is_empty() {
        let models: Vec<&str> = access
            .allowed_models
            .iter()
            .map(|model| model.trim())
            .filter(|model| !model.is_empty())
            .collect();
        body.insert("allowedModels".to_string(), json!(models));
    }
}

#[cfg(test)]
fn api_key_create_body(
    name: &str,
    remark: Option<&str>,
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    allow_ips: &[String],
    disabled: bool,
    limits: &ApiKeyLimitArgs<'_>,
) -> Value {
    api_key_create_body_with_access(
        name,
        remark,
        channel_scope,
        channels,
        tool_scope,
        tools,
        allow_ips,
        disabled,
        limits,
        &ApiKeyAccessArgs::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn api_key_create_body_with_access(
    name: &str,
    remark: Option<&str>,
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    allow_ips: &[String],
    disabled: bool,
    limits: &ApiKeyLimitArgs<'_>,
    access: &ApiKeyAccessArgs<'_>,
) -> Value {
    let mut body = Map::new();
    body.insert("name".to_string(), json!(name));
    if let Some(remark) = remark {
        body.insert("remark".to_string(), json!(remark));
    }
    apply_api_key_channel_fields(&mut body, channel_scope, channels, false, true);
    apply_api_key_tool_fields(&mut body, tool_scope, tools, false);
    if !allow_ips.is_empty() {
        body.insert("allowedIps".to_string(), json!(allow_ips));
    }
    body.insert("enabled".to_string(), json!(!disabled));
    apply_api_key_limit_fields(&mut body, limits, false, false, false);
    apply_api_key_access_fields(&mut body, access);
    Value::Object(body)
}

/// Builds the partial update body. No change flag is a local usage error
/// (exit code 2) instead of an approval dialog followed by a server 400.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn api_key_update_body(
    name: Option<&str>,
    remark: Option<&str>,
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    clear_channels: bool,
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    clear_tools: bool,
    allow_ips: &[String],
    clear_ips: bool,
    limits: &ApiKeyLimitArgs<'_>,
    clear_max_total_cost_usd: bool,
    clear_max_total_requests: bool,
    clear_rate_limit: bool,
) -> Result<Value, Failure> {
    api_key_update_body_with_access(
        name,
        remark,
        channel_scope,
        channels,
        clear_channels,
        tool_scope,
        tools,
        clear_tools,
        allow_ips,
        clear_ips,
        limits,
        clear_max_total_cost_usd,
        clear_max_total_requests,
        clear_rate_limit,
        &ApiKeyAccessArgs::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn api_key_update_body_with_access(
    name: Option<&str>,
    remark: Option<&str>,
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    clear_channels: bool,
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    clear_tools: bool,
    allow_ips: &[String],
    clear_ips: bool,
    limits: &ApiKeyLimitArgs<'_>,
    clear_max_total_cost_usd: bool,
    clear_max_total_requests: bool,
    clear_rate_limit: bool,
    access: &ApiKeyAccessArgs<'_>,
) -> Result<Value, Failure> {
    let mut body = Map::new();
    if let Some(name) = name {
        body.insert("name".to_string(), json!(name));
    }
    if let Some(remark) = remark {
        body.insert("remark".to_string(), json!(remark));
    }
    apply_api_key_channel_fields(&mut body, channel_scope, channels, clear_channels, false);
    apply_api_key_tool_fields(&mut body, tool_scope, tools, clear_tools);
    if clear_ips {
        body.insert("allowedIps".to_string(), json!([]));
    } else if !allow_ips.is_empty() {
        body.insert("allowedIps".to_string(), json!(allow_ips));
    }
    apply_api_key_limit_fields(
        &mut body,
        limits,
        clear_max_total_cost_usd,
        clear_max_total_requests,
        clear_rate_limit,
    );
    apply_api_key_access_fields(&mut body, access);
    if body.is_empty() {
        return Err(Failure::Usage(
            "plugin api-keys update needs --name, --remark, --channel, --clear-channels, --channel-scope, --tool, --tool-scope, --clear-tools, --allow-ip, --clear-ips, --max-total-cost-usd, --clear-max-total-cost-usd, --max-total-requests, --clear-max-total-requests, --expires-at, --clear-expires-at, --allowed-models, --clear-allowed-models, --window-mode, --rpm, --rph, --rpd, --tpm, --max-concurrent, --queue-size, --queue-timeout-ms or --clear-rate-limit"
                .to_string(),
        ));
    }
    Ok(Value::Object(body))
}

/// Maps the quota and rate-limit flags onto `maxTotalCostUsd`,
/// `maxTotalRequests` and `rateLimit`. On create only explicitly passed
/// fields are sent; on update the `--clear-*` flags send the clearing values
/// (`""`, `0`, `{}`). `rateLimit` is only inserted when at least one of its
/// fields was passed so an unrelated update keeps the stored config.
fn apply_api_key_limit_fields(
    body: &mut Map<String, Value>,
    limits: &ApiKeyLimitArgs<'_>,
    clear_max_total_cost_usd: bool,
    clear_max_total_requests: bool,
    clear_rate_limit: bool,
) {
    if clear_max_total_cost_usd {
        body.insert("maxTotalCostUsd".to_string(), json!(""));
    } else if let Some(max_total_cost_usd) = limits.max_total_cost_usd {
        body.insert(
            "maxTotalCostUsd".to_string(),
            json!(max_total_cost_usd.trim()),
        );
    }
    if clear_max_total_requests {
        body.insert("maxTotalRequests".to_string(), json!(0));
    } else if let Some(max_total_requests) = limits.max_total_requests {
        body.insert("maxTotalRequests".to_string(), json!(max_total_requests));
    }
    if clear_rate_limit {
        body.insert("rateLimit".to_string(), json!({}));
    } else if let Some(rate_limit) = api_key_rate_limit_body(limits) {
        body.insert("rateLimit".to_string(), rate_limit);
    }
}

fn api_key_rate_limit_body(limits: &ApiKeyLimitArgs<'_>) -> Option<Value> {
    let mut rate_limit = Map::new();
    if let Some(window_mode) = limits.window_mode {
        rate_limit.insert(
            "windowMode".to_string(),
            json!(window_mode.trim()),
        );
    }
    for (key, value) in [
        ("rpm", limits.rpm),
        ("rph", limits.rph),
        ("rpd", limits.rpd),
        ("tpm", limits.tpm),
    ] {
        if let Some(value) = value {
            rate_limit.insert(key.to_string(), json!(value));
        }
    }
    if let Some(value) = limits.max_concurrent {
        rate_limit.insert("maxConcurrent".to_string(), json!(value));
    }
    if let Some(value) = limits.queue_size {
        rate_limit.insert("queueSize".to_string(), json!(value));
    }
    if let Some(value) = limits.queue_timeout_ms {
        rate_limit.insert("queueTimeoutMs".to_string(), json!(value));
    }
    if rate_limit.is_empty() {
        None
    } else {
        Some(Value::Object(rate_limit))
    }
}

/// Maps the channel restriction flags onto `channelScope` / `allowedChannelIds`.
/// Omitting both scope and list keeps the legacy "send only allowedChannelIds"
/// behavior; `clear_channels` keeps sending an empty legacy list.
fn apply_api_key_channel_fields(
    body: &mut Map<String, Value>,
    channel_scope: Option<ApiKeyScope>,
    channels: &[String],
    clear_channels: bool,
    creating: bool,
) {
    if clear_channels {
        body.insert("allowedChannelIds".to_string(), json!([]));
        return;
    }
    match channel_scope {
        Some(ApiKeyScope::Selected) if creating || !channels.is_empty() => {
            body.insert("channelScope".to_string(), json!("selected"));
            body.insert("allowedChannelIds".to_string(), json!(channels));
        }
        Some(scope) => {
            body.insert("channelScope".to_string(), json!(scope.as_api_str()));
        }
        None if !channels.is_empty() => {
            body.insert("allowedChannelIds".to_string(), json!(channels));
        }
        None => {}
    }
}

/// Maps the MCP tool flags onto `toolScope` / `allowedToolNames`. `--tool`
/// without `--tool-scope` implies `selected`; `--clear-tools` resets to `all`.
fn apply_api_key_tool_fields(
    body: &mut Map<String, Value>,
    tool_scope: Option<ApiKeyScope>,
    tools: &[String],
    clear_tools: bool,
) {
    if clear_tools {
        body.insert("toolScope".to_string(), json!("all"));
        body.insert("allowedToolNames".to_string(), json!([]));
        return;
    }
    match tool_scope {
        Some(ApiKeyScope::Selected) => {
            body.insert("toolScope".to_string(), json!("selected"));
            if !tools.is_empty() {
                body.insert("allowedToolNames".to_string(), json!(trimmed_names(tools)));
            }
        }
        Some(scope) => {
            body.insert("toolScope".to_string(), json!(scope.as_api_str()));
        }
        None if !tools.is_empty() => {
            body.insert("toolScope".to_string(), json!("selected"));
            body.insert("allowedToolNames".to_string(), json!(trimmed_names(tools)));
        }
        None => {}
    }
}

fn trimmed_names(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim().to_string())
        .collect()
}

/// Builds the network body. At least one flag is required locally (exit code
/// 2) so an empty PUT never opens an approval dialog just to fail with 400.
fn api_key_network_body(
    allow_remote: Option<bool>,
    allow_ips: &[String],
    clear_ips: bool,
) -> Result<Value, Failure> {
    if allow_remote.is_none() && allow_ips.is_empty() && !clear_ips {
        return Err(Failure::Usage(
            "plugin api-keys network needs --allow-remote, --allow-ip or --clear-ips".to_string(),
        ));
    }
    let mut body = Map::new();
    if let Some(allow_remote) = allow_remote {
        body.insert("allowRemote".to_string(), json!(allow_remote));
    }
    if clear_ips {
        body.insert("allowedIps".to_string(), json!([]));
    } else if !allow_ips.is_empty() {
        body.insert("allowedIps".to_string(), json!(allow_ips));
    }
    Ok(Value::Object(body))
}

/// Reads a JSON object from inline JSON, a file path, or `-` for stdin.
fn read_json_body_source(source: &str, flag: &str) -> Result<Value, Failure> {
    let trimmed = source.trim();
    if trimmed.starts_with('{') {
        return parse_json_object(trimmed, flag);
    }
    read_json_object_source(source, flag)
}

/// Builds the `PUT /v1/plugins/api-keys/ip-bans/policy` body. Explicit flags
/// and `--json-body` are mutually exclusive (also enforced by clap).
fn api_key_ip_ban_policy_body(
    enabled: Option<bool>,
    threshold: Option<u32>,
    window_secs: Option<u64>,
    ban_minutes: Option<u64>,
    exempt_loopback: Option<bool>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if let Some(json_body) = json_body {
        return read_json_body_source(json_body, "--json-body");
    }
    let mut body = Map::new();
    if let Some(enabled) = enabled {
        body.insert("enabled".to_string(), json!(enabled));
    }
    if let Some(threshold) = threshold {
        body.insert("threshold".to_string(), json!(threshold));
    }
    if let Some(window_secs) = window_secs {
        body.insert("windowSecs".to_string(), json!(window_secs));
    }
    if let Some(ban_minutes) = ban_minutes {
        body.insert("banMinutes".to_string(), json!(ban_minutes));
    }
    if let Some(exempt_loopback) = exempt_loopback {
        body.insert("exemptLoopback".to_string(), json!(exempt_loopback));
    }
    if body.is_empty() {
        return Err(Failure::Usage(
            "plugin api-keys ip-bans policy needs at least one policy flag or --json-body"
                .to_string(),
        ));
    }
    Ok(Value::Object(body))
}

/// Builds the `POST /v1/plugins/api-keys/ip-bans` body. Omitted duration
/// defaults to 60 minutes; `--permanent` sends `durationMinutes: 0`.
fn api_key_ip_ban_body(
    ip: &str,
    duration_minutes: Option<u64>,
    permanent: bool,
    reason: Option<&str>,
) -> Result<Value, Failure> {
    let ip = require_non_empty(ip, "IP address")?;
    if permanent && duration_minutes.is_some() {
        return Err(Failure::Usage(
            "--permanent and --duration-minutes cannot be used together".to_string(),
        ));
    }
    let duration = if permanent {
        0
    } else {
        duration_minutes.unwrap_or(60)
    };
    let mut body = Map::new();
    body.insert("ip".to_string(), json!(ip));
    body.insert("durationMinutes".to_string(), json!(duration));
    if let Some(reason) = reason {
        let trimmed = reason.trim();
        if !trimmed.is_empty() {
            body.insert("reason".to_string(), json!(trimmed));
        }
    }
    Ok(Value::Object(body))
}

/// Builds the `DELETE /v1/plugins/api-keys/ip-bans` body for one IP.
fn api_key_ip_ban_delete_body(ip: &str) -> Result<Value, Failure> {
    let ip = require_non_empty(ip, "IP address")?;
    Ok(json!({ "ip": ip }))
}

/// `--json` stays the raw server response. The human form marks creation and
/// rotation so `print_human` can add the "full secret lives in the desktop" note.
fn api_key_secret_output(json_mode: bool, response: Value) -> Value {
    if json_mode {
        return response;
    }
    json!({ "apiKey": response, "secretHint": true })
}

/// `aitoolbox plugin checkin ...`: schedule snapshot, plans, retry rules and
/// run history. Every write goes through the control API's approval gate.
fn run_plugin_checkin(
    client: &Client,
    command: &PluginCheckinCommand,
) -> Result<Value, Failure> {
    match command {
        PluginCheckinCommand::Status => Ok(client
            .request(Method::Get, "/v1/plugins/checkin", None)?
            .body),
        PluginCheckinCommand::SetEnabled { enabled } => Ok(client
            .request(
                Method::Put,
                "/v1/plugins/checkin/enabled",
                Some(&json!({ "enabled": enabled })),
            )?
            .body),
        PluginCheckinCommand::PlanUpsert {
            id,
            name,
            start,
            end,
            providers,
            enabled,
            json_body,
        } => {
            let body = checkin_plan_upsert_body(
                name.as_deref(),
                start.as_deref(),
                end.as_deref(),
                providers,
                *enabled,
                json_body.as_deref(),
            )?;
            let (method, path) = match id {
                Some(id) => (Method::Put, checkin_plan_path(id)),
                None => (Method::Post, "/v1/plugins/checkin/plans".to_string()),
            };
            Ok(client.request(method, &path, Some(&body))?.body)
        }
        PluginCheckinCommand::PlanEnable { id } => Ok(client
            .request(
                Method::Put,
                &format!("{}/enabled", checkin_plan_path(id)),
                Some(&json!({ "enabled": true })),
            )?
            .body),
        PluginCheckinCommand::PlanDisable { id } => Ok(client
            .request(
                Method::Put,
                &format!("{}/enabled", checkin_plan_path(id)),
                Some(&json!({ "enabled": false })),
            )?
            .body),
        PluginCheckinCommand::PlanDelete { id } => Ok(client
            .request(Method::Delete, &checkin_plan_path(id), None)?
            .body),
        PluginCheckinCommand::PlanRun { id } => Ok(client
            .request(
                Method::Post,
                &format!("{}/run", checkin_plan_path(id)),
                Some(&json!({})),
            )?
            .body),
        PluginCheckinCommand::Retry {
            auto_retry,
            delay_minutes,
            max_retries,
            fixed_retry,
            fixed_times,
            clear_fixed_times,
            json_body,
        } => {
            let body = checkin_retry_body(
                *auto_retry,
                *delay_minutes,
                *max_retries,
                *fixed_retry,
                fixed_times,
                *clear_fixed_times,
                json_body.as_deref(),
            )?;
            Ok(client
                .request(Method::Put, "/v1/plugins/checkin/retry", Some(&body))?
                .body)
        }
        PluginCheckinCommand::Runs {
            range,
            provider,
            source,
            outcome,
            search,
            limit,
        } => Ok(client
            .request(
                Method::Get,
                &checkin_runs_path(
                    range.as_deref(),
                    provider.as_deref(),
                    source.as_deref(),
                    outcome.as_deref(),
                    search.as_deref(),
                    *limit,
                ),
                None,
            )?
            .body),
        PluginCheckinCommand::RunsClear => Ok(client
            .request(Method::Delete, "/v1/plugins/checkin/runs", None)?
            .body),
    }
}

fn checkin_plan_path(id: &str) -> String {
    format!("/v1/plugins/checkin/plans/{}", encode_segment(id))
}

/// Builds the plan body from flags, or loads a full `CheckinPlanInput` JSON
/// object from `--json-body`. Omitted flags use the server defaults.
fn checkin_plan_upsert_body(
    name: Option<&str>,
    start: Option<&str>,
    end: Option<&str>,
    providers: &[String],
    enabled: Option<bool>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if let Some(source) = json_body {
        let text = read_source(source)?;
        return parse_json_object(&text, "--json-body");
    }
    let mut body = Map::new();
    body.insert("name".to_string(), json!(name.unwrap_or("")));
    body.insert("startTime".to_string(), json!(start.unwrap_or("07:00")));
    body.insert("endTime".to_string(), json!(end.unwrap_or("07:30")));
    body.insert(
        "providers".to_string(),
        Value::Array(checkin_provider_specs(providers)?),
    );
    if let Some(enabled) = enabled {
        body.insert("enabled".to_string(), json!(enabled));
    }
    Ok(Value::Object(body))
}

/// Parses repeatable `--provider PROVIDER_ID[=HH:mm]` specs into plan provider
/// objects. A malformed spec is a local usage error (exit code 2).
fn checkin_provider_specs(specs: &[String]) -> Result<Vec<Value>, Failure> {
    let mut providers = Vec::with_capacity(specs.len());
    for spec in specs {
        let (provider_id, custom_start_time) = match spec.split_once('=') {
            Some((provider_id, custom)) => (provider_id.trim(), Some(custom.trim())),
            None => (spec.trim(), None),
        };
        if provider_id.is_empty() {
            return Err(Failure::Usage(format!(
                "Invalid --provider '{spec}': provider id is required (use PROVIDER_ID[=HH:mm])"
            )));
        }
        let mut entry = Map::new();
        entry.insert("providerId".to_string(), json!(provider_id));
        if let Some(custom) = custom_start_time {
            if !is_checkin_hhmm(custom) {
                return Err(Failure::Usage(format!(
                    "Invalid --provider '{spec}': custom start time must be HH:mm"
                )));
            }
            entry.insert("customStartTime".to_string(), json!(custom));
        }
        providers.push(Value::Object(entry));
    }
    Ok(providers)
}

/// Strict `HH:mm` check (24-hour clock) for locally parsed compound flags.
fn is_checkin_hhmm(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    if !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return false;
    }
    let hour = u32::from(bytes[0] - b'0') * 10 + u32::from(bytes[1] - b'0');
    let minute = u32::from(bytes[3] - b'0') * 10 + u32::from(bytes[4] - b'0');
    hour <= 23 && minute <= 59
}

/// Builds the partial retry body from flags, or loads a JSON object from
/// `--json-body`. Omitted flags keep their stored values on the server.
fn checkin_retry_body(
    auto_retry: Option<bool>,
    delay_minutes: Option<u32>,
    max_retries: Option<u32>,
    fixed_retry: Option<bool>,
    fixed_times: &[String],
    clear_fixed_times: bool,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if let Some(source) = json_body {
        let text = read_source(source)?;
        return parse_json_object(&text, "--json-body");
    }
    let mut body = Map::new();
    if let Some(value) = auto_retry {
        body.insert("autoRetryEnabled".to_string(), json!(value));
    }
    if let Some(value) = delay_minutes {
        body.insert("retryDelayMinutes".to_string(), json!(value));
    }
    if let Some(value) = max_retries {
        body.insert("maxRetriesPerDay".to_string(), json!(value));
    }
    if let Some(value) = fixed_retry {
        body.insert("fixedRetryEnabled".to_string(), json!(value));
    }
    if clear_fixed_times {
        body.insert("fixedRetryTimes".to_string(), json!([]));
    } else if !fixed_times.is_empty() {
        body.insert("fixedRetryTimes".to_string(), json!(fixed_times));
    }
    if body.is_empty() {
        return Err(Failure::Usage(
            "plugin checkin retry needs at least one retry flag or --json-body".to_string(),
        ));
    }
    Ok(Value::Object(body))
}

fn checkin_runs_path(
    range: Option<&str>,
    provider: Option<&str>,
    source: Option<&str>,
    outcome: Option<&str>,
    search: Option<&str>,
    limit: Option<usize>,
) -> String {
    let mut params = Vec::new();
    for (key, value) in [
        ("range", range),
        ("provider", provider),
        ("source", source),
        ("outcome", outcome),
        ("search", search),
    ] {
        if let Some(value) = value {
            params.push(format!("{key}={}", encode_query(value)));
        }
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    if params.is_empty() {
        "/v1/plugins/checkin/runs".to_string()
    } else {
        format!("/v1/plugins/checkin/runs?{}", params.join("&"))
    }
}

/// A probe performs a handshake and may discover a large transcript tree;
/// the server gives one reader job five minutes, so keep the local socket
/// alive for at least that long instead of the generic timeout.
fn reader_command_timeout(command: &ReaderCommand, base: u64) -> u64 {
    match command {
        ReaderCommand::Probe { .. } => base.max(300),
        _ => base,
    }
}

fn run_reader(cli: &Cli, command: &ReaderCommand) -> Result<Value, Failure> {
    let client = connect_with_timeout(cli, reader_command_timeout(command, cli.timeout))?;
    match command {
        ReaderCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/readers", None)?
            .body),
        ReaderCommand::Probe {
            plugin_id,
            reader_id,
            tool,
            source_kind,
            limit,
        } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/readers/probe",
                Some(&reader_probe_body(
                    plugin_id,
                    reader_id,
                    tool.as_deref(),
                    source_kind.as_deref(),
                    *limit,
                )),
            )?
            .body),
        ReaderCommand::RuntimeProbe { runtime, path } => Ok(client
            .request(
                Method::Post,
                "/v1/plugins/readers/runtime-probe",
                Some(&reader_runtime_probe_body(runtime, path.as_deref())),
            )?
            .body),
    }
}

fn reader_probe_body(
    plugin_id: &str,
    reader_id: &str,
    tool: Option<&str>,
    source_kind: Option<&str>,
    limit: Option<usize>,
) -> Value {
    let mut body = Map::new();
    body.insert("pluginId".to_string(), json!(plugin_id));
    body.insert("readerId".to_string(), json!(reader_id));
    if let Some(tool) = tool {
        body.insert("toolKey".to_string(), json!(tool));
    }
    if let Some(source_kind) = source_kind {
        body.insert("sourceKind".to_string(), json!(source_kind));
    }
    if let Some(limit) = limit {
        body.insert("limit".to_string(), json!(limit));
    }
    Value::Object(body)
}

fn reader_runtime_probe_body(runtime: &str, path: Option<&str>) -> Value {
    let mut body = Map::new();
    body.insert("runtime".to_string(), json!(runtime));
    if let Some(path) = path {
        body.insert("path".to_string(), json!(path));
    }
    Value::Object(body)
}

fn run_cli_command(cli: &Cli, command: &CliCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        CliCommand::List => Ok(client.request(Method::Get, "/v1/clis", None)?.body),
        CliCommand::Paths { cli: key } => {
            check_cli_key(key)?;
            Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/clis/{}/paths", encode_segment(key)),
                    None,
                )?
                .body)
        }
    }
}

fn run_provider(cli: &Cli, command: &ProviderCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        ProviderCommand::List { cli: key } => {
            check_cli_key(key)?;
            Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/clis/{}/providers", encode_segment(key)),
                    None,
                )?
                .body)
        }
        ProviderCommand::Get { cli: key, id } => {
            check_cli_key(key)?;
            Ok(client
                .request(
                    Method::Get,
                    &format!(
                        "/v1/clis/{}/providers/{}",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    None,
                )?
                .body)
        }
        ProviderCommand::Create { cli: key, fields } => {
            check_cli_key(key)?;
            let body = provider_body(fields)?;
            Ok(client
                .request(
                    Method::Post,
                    &format!("/v1/clis/{}/providers", encode_segment(key)),
                    Some(&body),
                )?
                .body)
        }
        ProviderCommand::Update {
            cli: key,
            id,
            fields,
        } => {
            check_cli_key(key)?;
            let body = provider_body(fields)?;
            Ok(client
                .request(
                    Method::Patch,
                    &format!(
                        "/v1/clis/{}/providers/{}",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ProviderCommand::Delete { cli: key, id } => {
            check_cli_key(key)?;
            Ok(client
                .request(
                    Method::Delete,
                    &format!(
                        "/v1/clis/{}/providers/{}",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    None,
                )?
                .body)
        }
        ProviderCommand::Apply {
            cli: key,
            id,
            model,
        } => {
            check_cli_key(key)?;
            let body = json!({ "modelId": model });
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/clis/{}/providers/{}/apply",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ProviderCommand::Test {
            cli: key,
            id,
            model,
            prompt,
        } => {
            check_cli_key(key)?;
            let body = json!({
                "modelIds": model.iter().cloned().collect::<Vec<_>>(),
                "prompt": prompt,
            });
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/clis/{}/providers/{}/test",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ProviderCommand::FetchModels { cli: key, id } => {
            check_cli_key(key)?;
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/clis/{}/providers/{}/fetch-models",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    Some(&json!({})),
                )?
                .body)
        }
    }
}

fn run_model(cli: &Cli, command: &ModelCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        ModelCommand::List { cli: key, provider } => Ok(client
            .request(
                Method::Get,
                &format!(
                    "/v1/clis/{}/providers/{}/models",
                    encode_segment(key),
                    encode_segment(provider)
                ),
                None,
            )?
            .body),
        ModelCommand::Add {
            cli: key,
            provider,
            id,
            name,
        } => {
            let body = json!({ "modelId": id, "name": name });
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/clis/{}/providers/{}/models",
                        encode_segment(key),
                        encode_segment(provider)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ModelCommand::Delete {
            cli: key,
            provider,
            id,
        } => Ok(client
            .request(
                Method::Delete,
                &format!(
                    "/v1/clis/{}/providers/{}/models/{}",
                    encode_segment(key),
                    encode_segment(provider),
                    encode_segment(id)
                ),
                None,
            )?
            .body),
        ModelCommand::Default {
            cli: key,
            provider,
            id,
        } => {
            let body = json!({ "modelId": id });
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/clis/{}/providers/{}/default-model",
                        encode_segment(key),
                        encode_segment(provider)
                    ),
                    Some(&body),
                )?
                .body)
        }
    }
}

fn run_config(cli: &Cli, command: &ConfigCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        ConfigCommand::Get { cli: key, scope } => {
            check_cli_key(key)?;
            let path = with_scope(
                format!("/v1/clis/{}/config", encode_segment(key)),
                scope.as_deref(),
            );
            Ok(client.request(Method::Get, &path, None)?.body)
        }
        ConfigCommand::Set {
            cli: key,
            file,
            mode,
            root_dir,
            clear_root_dir,
            scope,
        } => {
            check_cli_key(key)?;
            let text = read_source(file)?;
            let config = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
            let body = json!({
                "config": config,
                "mode": match mode {
                    ConfigMode::Patch => "patch",
                    ConfigMode::Replace => "replace",
                },
                "rootDir": root_dir,
                "clearRootDir": clear_root_dir,
            });
            let path = with_scope(
                format!("/v1/clis/{}/config", encode_segment(key)),
                scope.as_deref(),
            );
            Ok(client.request(Method::Put, &path, Some(&body))?.body)
        }
        ConfigCommand::Extract { cli: key, scope } => {
            check_cli_key(key)?;
            let path = with_scope(
                format!("/v1/clis/{}/config/extract", encode_segment(key)),
                scope.as_deref(),
            );
            Ok(client.request(Method::Post, &path, Some(&json!({})))?.body)
        }
    }
}

fn run_prompt(cli: &Cli, command: &PromptCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        PromptCommand::List { cli: key } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/clis/{}/prompts", encode_segment(key)),
                None,
            )?
            .body),
        PromptCommand::Create {
            cli: key,
            name,
            content_file,
        } => {
            check_cli_key(key)?;
            let content = read_source(content_file)?;
            let body = json!({ "name": name, "content": content });
            Ok(client
                .request(
                    Method::Post,
                    &format!("/v1/clis/{}/prompts", encode_segment(key)),
                    Some(&body),
                )?
                .body)
        }
        PromptCommand::Update {
            cli: key,
            id,
            name,
            content_file,
        } => {
            check_cli_key(key)?;
            // Either field may be updated alone. The backend fills the missing
            // half from the stored preset, so sending only what changed keeps
            // a rename from rewriting the content and vice versa.
            if name.is_none() && content_file.is_none() {
                return Err(Failure::Usage(
                    "prompt update needs --name and/or --content-file".to_string(),
                ));
            }
            let mut body = json!({ "id": id });
            if let Some(name) = name {
                body["name"] = json!(name);
            }
            if let Some(path) = content_file {
                body["content"] = json!(read_source(path)?);
            }
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/clis/{}/prompts/{}",
                        encode_segment(key),
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        PromptCommand::Delete { cli: key, id } => Ok(client
            .request(
                Method::Delete,
                &format!(
                    "/v1/clis/{}/prompts/{}",
                    encode_segment(key),
                    encode_segment(id)
                ),
                None,
            )?
            .body),
        PromptCommand::Apply { cli: key, id } => Ok(client
            .request(
                Method::Post,
                &format!(
                    "/v1/clis/{}/prompts/{}/apply",
                    encode_segment(key),
                    encode_segment(id)
                ),
                Some(&json!({})),
            )?
            .body),
        PromptCommand::Disable { cli: key, id } => Ok(client
            .request(
                Method::Post,
                &format!("/v1/clis/{}/prompts/disable", encode_segment(key)),
                Some(&json!({ "id": id })),
            )?
            .body),
    }
}

fn run_gateway(cli: &Cli, command: &GatewayCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        GatewayCommand::Status => Ok(client
            .request(Method::Get, "/v1/gateway/status", None)?
            .body),
        GatewayCommand::Start => Ok(client
            .request(Method::Post, "/v1/gateway/start", Some(&json!({})))?
            .body),
        GatewayCommand::Stop => Ok(client
            .request(Method::Post, "/v1/gateway/stop", Some(&json!({})))?
            .body),
        GatewayCommand::Restart => Ok(client
            .request(Method::Post, "/v1/gateway/restart", Some(&json!({})))?
            .body),
        GatewayCommand::Logs {
            page,
            limit,
            only_failed,
            cli: key,
        } => {
            let mut path = format!("/v1/gateway/logs?page={page}&pageSize={limit}");
            if *only_failed {
                path.push_str("&onlyFailed=true");
            }
            if let Some(key) = key {
                path.push_str("&cliKey=");
                path.push_str(&encode_query(key));
            }
            Ok(client.request(Method::Get, &path, None)?.body)
        }
        GatewayCommand::Health => Ok(client
            .request(Method::Get, "/v1/gateway/health", None)?
            .body),
        GatewayCommand::DedupeDiagnose { cli: key, limit } => Ok(client
            .request(
                Method::Get,
                &dedupe_diagnose_path(key.as_deref(), *limit),
                None,
            )?
            .body),
        GatewayCommand::ResetHealth => Ok(client
            .request(Method::Post, "/v1/gateway/health/reset", Some(&json!({})))?
            .body),
        GatewayCommand::Clis => Ok(client
            .request(Method::Get, "/v1/gateway/clis", None)?
            .body),
        GatewayCommand::Switch { cli: key, provider } => {
            let body = json!({ "cliKey": key, "providerId": provider });
            Ok(client
                .request(Method::Post, "/v1/gateway/takeover/switch", Some(&body))?
                .body)
        }
        GatewayCommand::Engage {
            cli: key,
            mode,
            provider_ids,
            separator,
        } => {
            match mode {
                TakeoverMode::Single if provider_ids.is_empty() => {
                    return Err(Failure::Usage(
                        "--mode single requires --provider <id>".to_string(),
                    ))
                }
                TakeoverMode::Aggregate if provider_ids.is_empty() => {
                    return Err(Failure::Usage(
                        "--mode aggregate requires at least one --provider".to_string(),
                    ))
                }
                _ => {}
            }
            let mode = match mode {
                TakeoverMode::Single => "single",
                TakeoverMode::Failover => "failover",
                TakeoverMode::Aggregate => "aggregate",
            };
            let body = json!({
                "cliKey": key,
                "mode": mode,
                "providerId": provider_ids.first(),
                "providerIds": provider_ids,
                "separator": separator,
            });
            Ok(client
                .request(Method::Post, "/v1/gateway/takeover/engage", Some(&body))?
                .body)
        }
        GatewayCommand::Restore { cli: key } => {
            let body = json!({ "cliKey": key });
            Ok(client
                .request(Method::Post, "/v1/gateway/takeover/restore", Some(&body))?
                .body)
        }
        GatewayCommand::Settings { json_body } => {
            send_settings_request(&client, "/v1/gateway/settings", json_body)
        }
    }
}

/// `GET /v1/gateway/dedupe-diagnose` query. The server clamps `limit` to
/// `1..=100`; the CLI only forwards the user's value.
fn dedupe_diagnose_path(cli: Option<&str>, limit: u32) -> String {
    let mut path = format!("/v1/gateway/dedupe-diagnose?limit={limit}");
    if let Some(key) = cli {
        path.push_str("&cliKey=");
        path.push_str(&encode_query(key));
    }
    path
}

/// `None` is a read; any supplied source (even `{}`) is a write so the server
/// reports an empty or unknown patch instead of silently reading.
fn settings_request_body(source: &Option<String>) -> Result<Option<Value>, Failure> {
    match source {
        None => Ok(None),
        Some(source) => Ok(Some(optional_json_object(Some(source.as_str()))?)),
    }
}

fn send_settings_request(
    client: &Client,
    path: &str,
    json_body: &Option<String>,
) -> Result<Value, Failure> {
    match settings_request_body(json_body)? {
        None => Ok(client.request(Method::Get, path, None)?.body),
        Some(body) => Ok(client.request(Method::Put, path, Some(&body))?.body),
    }
}

fn run_app_settings(cli: &Cli, json_body: &Option<String>) -> Result<Value, Failure> {
    let client = connect(cli)?;
    send_settings_request(&client, "/v1/settings", json_body)
}

fn run_privacy(cli: &Cli, command: &PrivacyCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        PrivacyCommand::Settings { json_body } => {
            send_settings_request(&client, "/v1/privacy/settings", json_body)
        }
    }
}

fn run_pricing(cli: &Cli, command: &PricingCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        PricingCommand::List { query } => Ok(client
            .request(Method::Get, &pricing_list_path(query.as_deref()), None)?
            .body),
        PricingCommand::Resolve { model_id } => {
            let model_id = model_id.trim();
            if model_id.is_empty() {
                return Err(Failure::Usage(
                    "pricing resolve needs a non-empty model id".to_string(),
                ));
            }
            Ok(client
                .request(Method::Get, &pricing_resolve_path(model_id), None)?
                .body)
        }
        PricingCommand::Set {
            model_id,
            display_name,
            input,
            output,
            cache_read,
            cache_write,
            json_body,
        } => {
            let body = pricing_body(
                model_id.as_deref(),
                display_name.as_deref(),
                input.as_deref(),
                output.as_deref(),
                cache_read.as_deref(),
                cache_write.as_deref(),
                json_body.as_deref(),
            )?;
            Ok(client
                .request(Method::Put, "/v1/gateway/pricing", Some(&body))?
                .body)
        }
        PricingCommand::Delete { model_id } => {
            let model_id = model_id.trim();
            if model_id.is_empty() {
                return Err(Failure::Usage(
                    "pricing delete needs a non-empty model id".to_string(),
                ));
            }
            Ok(client
                .request(Method::Delete, &pricing_delete_path(model_id), None)?
                .body)
        }
        PricingCommand::Sync => Ok(client
            .request(Method::Post, "/v1/gateway/pricing/sync", Some(&json!({})))?
            .body),
    }
}

fn run_catalog(cli: &Cli, command: &CatalogCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        CatalogCommand::Status => Ok(client
            .request(Method::Get, "/v1/catalog/status", None)?
            .body),
        CatalogCommand::Sync => Ok(client
            .request(Method::Post, "/v1/catalog/sync", Some(&json!({})))?
            .body),
    }
}

const UI_STORAGE_ITEM_PATH: &str = "/v1/ui/storage/item";
const UI_STORAGE_CLEAR_PATH: &str = "/v1/ui/storage/clear";
const UI_STORAGE_PREVIEW_MAX_CHARS: usize = 80;

/// One control API request for the frontend `window.localStorage` namespace.
/// Built before the discovery file is read so flag, JSON and stdin usage errors
/// stay local (exit code 2) even when the desktop app is not running.
#[derive(Debug, PartialEq)]
struct UiStorageRequest {
    method: Method,
    path: String,
    body: Option<Value>,
}

fn ui_storage_list_path(prefix: Option<&str>, keys_only: bool) -> String {
    let mut query = Vec::new();
    if let Some(prefix) = prefix.filter(|prefix| !prefix.is_empty()) {
        query.push(format!("prefix={}", encode_query(prefix)));
    }
    if keys_only {
        query.push("keysOnly=true".to_string());
    }
    if query.is_empty() {
        "/v1/ui/storage".to_string()
    } else {
        format!("/v1/ui/storage?{}", query.join("&"))
    }
}

fn ui_storage_item_path(key: &str) -> String {
    format!("{UI_STORAGE_ITEM_PATH}?key={}", encode_query(key))
}

/// Keys are opaque localStorage strings: only an empty key is rejected, and
/// surrounding whitespace is preserved (matching the backend route).
fn validate_ui_storage_key(key: &str) -> Result<(), Failure> {
    if key.is_empty() {
        return Err(Failure::Usage("ui-storage key cannot be empty".to_string()));
    }
    Ok(())
}

fn validate_ui_storage_value_source(
    value: Option<&str>,
    value_stdin: bool,
    json_value: Option<&str>,
) -> Result<(), Failure> {
    let sources =
        usize::from(value.is_some()) + usize::from(value_stdin) + usize::from(json_value.is_some());
    if sources != 1 {
        return Err(Failure::Usage(
            "ui-storage set needs exactly one of --value, --value-stdin or --json-value"
                .to_string(),
        ));
    }
    Ok(())
}

/// Parses `--json-value` and stores it as a compact JSON string, matching the
/// string-only `localStorage.setItem` contract.
fn resolve_ui_storage_json_value(raw: &str) -> Result<String, Failure> {
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|error| Failure::Usage(format!("--json-value is not valid JSON: {error}")))?;
    serde_json::to_string(&parsed)
        .map_err(|error| Failure::Usage(format!("Cannot encode --json-value: {error}")))
}

fn resolve_ui_storage_value(
    value: Option<&str>,
    value_stdin: bool,
    json_value: Option<&str>,
    stdin_value: Option<&str>,
) -> Result<String, Failure> {
    validate_ui_storage_value_source(value, value_stdin, json_value)?;
    if let Some(value) = value {
        return Ok(value.to_string());
    }
    if value_stdin {
        return stdin_value
            .map(str::to_string)
            .ok_or_else(|| Failure::Usage("--value-stdin requires a value on stdin".to_string()));
    }
    resolve_ui_storage_json_value(json_value.unwrap_or_default())
}

fn ui_storage_clear_body(prefix: Option<&str>, all: bool) -> Result<Value, Failure> {
    match (prefix, all) {
        (Some(prefix), false) if !prefix.is_empty() => Ok(json!({ "prefix": prefix })),
        (Some(_), false) => Err(Failure::Usage(
            "ui-storage clear --prefix cannot be empty".to_string(),
        )),
        (None, true) => Ok(json!({ "all": true })),
        _ => Err(Failure::Usage(
            "ui-storage clear needs exactly one of --prefix or --all".to_string(),
        )),
    }
}

fn build_ui_storage_request(
    command: &UiStorageCommand,
    stdin_value: Option<&str>,
) -> Result<UiStorageRequest, Failure> {
    match command {
        UiStorageCommand::List { prefix, keys_only } => Ok(UiStorageRequest {
            method: Method::Get,
            path: ui_storage_list_path(prefix.as_deref(), *keys_only),
            body: None,
        }),
        UiStorageCommand::Get { key } => {
            validate_ui_storage_key(key)?;
            Ok(UiStorageRequest {
                method: Method::Get,
                path: ui_storage_item_path(key),
                body: None,
            })
        }
        UiStorageCommand::Set {
            key,
            value,
            value_stdin,
            json_value,
        } => {
            validate_ui_storage_key(key)?;
            let resolved = resolve_ui_storage_value(
                value.as_deref(),
                *value_stdin,
                json_value.as_deref(),
                stdin_value,
            )?;
            Ok(UiStorageRequest {
                method: Method::Put,
                path: UI_STORAGE_ITEM_PATH.to_string(),
                body: Some(json!({ "key": key, "value": resolved })),
            })
        }
        UiStorageCommand::Delete { key } => {
            validate_ui_storage_key(key)?;
            Ok(UiStorageRequest {
                method: Method::Delete,
                path: ui_storage_item_path(key),
                body: None,
            })
        }
        UiStorageCommand::Clear { prefix, all } => Ok(UiStorageRequest {
            method: Method::Post,
            path: UI_STORAGE_CLEAR_PATH.to_string(),
            body: Some(ui_storage_clear_body(prefix.as_deref(), *all)?),
        }),
    }
}

/// Trims trailing CR/LF from a value read from stdin while keeping internal
/// line breaks intact (same contract as `plugin tasks notify send --body-stdin`).
fn normalize_ui_storage_stdin(raw: &str) -> String {
    raw.trim_end_matches(['\r', '\n']).to_string()
}

fn run_ui_storage(cli: &Cli, command: &UiStorageCommand) -> Result<Value, Failure> {
    // Validate before reading stdin or the discovery file: an empty key or a
    // bad flag combination is a usage error even when the app is not running.
    let stdin_value = match command {
        UiStorageCommand::Set {
            key,
            value,
            value_stdin,
            json_value,
        } => {
            validate_ui_storage_key(key)?;
            validate_ui_storage_value_source(
                value.as_deref(),
                *value_stdin,
                json_value.as_deref(),
            )?;
            if *value_stdin {
                Some(normalize_ui_storage_stdin(&read_stdin()?))
            } else {
                None
            }
        }
        _ => None,
    };
    let request = build_ui_storage_request(command, stdin_value.as_deref())?;
    let client = connect(cli)?;
    Ok(client
        .request(request.method, &request.path, request.body.as_ref())?
        .body)
}

/// Updating a Skill can block on a git fetch (and on desktop approval), so the
/// update subcommand keeps the same 600s floor as single plugin updates.
fn skills_command_timeout(command: &SkillsCommand, base: u64) -> u64 {
    match command {
        SkillsCommand::Update { .. } => base.max(600),
        SkillsCommand::List => base,
    }
}

fn skill_update_path(id: &str) -> String {
    format!("/v1/skills/{}/update", encode_segment(id))
}

fn run_skills(cli: &Cli, command: &SkillsCommand) -> Result<Value, Failure> {
    match command {
        SkillsCommand::List => {
            let client = connect(cli)?;
            Ok(client.request(Method::Get, "/v1/skills", None)?.body)
        }
        SkillsCommand::Update { id } => {
            // Validate before touching the discovery file: an empty ID is a
            // usage error even when the desktop app is not running.
            if id.trim().is_empty() {
                return Err(Failure::Usage("Skill ID cannot be empty".to_string()));
            }
            let client = connect_with_timeout(cli, skills_command_timeout(command, cli.timeout))?;
            let path = skill_update_path(id);
            Ok(client
                .request(Method::Post, &path, Some(&json!({})))?
                .body)
        }
    }
}

fn ensure_mcp_id(id: &str) -> Result<(), Failure> {
    if id.trim().is_empty() {
        Err(Failure::Usage("MCP server ID cannot be empty".to_string()))
    } else {
        Ok(())
    }
}

fn normalize_cli_tool(raw: &str, flag: &str) -> Result<String, Failure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err(Failure::Usage(format!("{flag} value cannot be empty")))
    } else {
        Ok(trimmed.to_string())
    }
}

fn normalize_cli_tool_values(values: &[String], flag: &str) -> Result<Vec<String>, Failure> {
    values
        .iter()
        .map(|raw| normalize_cli_tool(raw, flag))
        .collect()
}

fn mcp_server_path(id: &str) -> String {
    format!("/v1/mcp/servers/{}", encode_segment(id))
}

fn mcp_server_action_path(id: &str, action: &str) -> String {
    format!("/v1/mcp/servers/{}/{}", encode_segment(id), action)
}

fn mcp_server_tool_path(id: &str, tool: &str) -> String {
    format!(
        "/v1/mcp/servers/{}/tools/{}",
        encode_segment(id),
        encode_segment(tool)
    )
}

/// MCP scan/sync/import talk to tools and can wait on slow upstream configs.
fn mcp_command_timeout(command: &McpCommand, base: u64) -> u64 {
    match command {
        McpCommand::Scan | McpCommand::Sync { .. } | McpCommand::Import { .. } => base.max(180),
        _ => base,
    }
}

/// Picks the field spelling already present in `--json-body` so a flag override
/// never leaves both a snake_case and a camelCase alias in the same object
/// (the server rejects duplicate aliases as a 400).
fn set_mcp_alias(object: &mut Map<String, Value>, snake: &str, camel: &str, value: Value) {
    let key = if object.contains_key(camel) && !object.contains_key(snake) {
        camel
    } else {
        snake
    };
    object.insert(key.to_string(), value);
}

fn mcp_config_field_key(object: &Map<String, Value>) -> Result<&'static str, Failure> {
    match (
        object.contains_key("server_config"),
        object.contains_key("serverConfig"),
    ) {
        (true, true) => Err(Failure::Usage(
            "--json-body must not contain both 'server_config' and 'serverConfig'".to_string(),
        )),
        (false, true) => Ok("serverConfig"),
        _ => Ok("server_config"),
    }
}

/// Writes `--command` / `--arg` / `--url` into `server_config` without dropping
/// other keys (`env`, `headers`, `args`, ...) already present in `--json-body`.
fn write_mcp_config_flags(
    body: &mut Value,
    command: Option<&String>,
    args: &[String],
    url: Option<&String>,
) -> Result<(), Failure> {
    if command.is_none() && args.is_empty() && url.is_none() {
        return Ok(());
    }
    let object = body.as_object_mut().expect("body is an object");
    let config_key = mcp_config_field_key(object)?;
    if !object.contains_key(config_key) {
        object.insert(config_key.to_string(), json!({}));
    }
    let config = object
        .get_mut(config_key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            Failure::Usage(format!(
                "--json-body '{config_key}' must be a JSON object"
            ))
        })?;
    if let Some(command) = command {
        config.insert("command".to_string(), json!(command));
    }
    if !args.is_empty() {
        config.insert("args".to_string(), json!(args));
    }
    if let Some(url) = url {
        config.insert("url".to_string(), json!(url));
    }
    Ok(())
}

/// `--json-body` is the base object; explicit flags override matching fields.
fn mcp_create_body(fields: &McpCreateFields) -> Result<Value, Failure> {
    let tools = normalize_cli_tool_values(&fields.tools, "--tool")?;
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    {
        let object = body.as_object_mut().expect("body is an object");
        if let Some(name) = &fields.name {
            object.insert("name".to_string(), json!(name));
        }
        if let Some(server_type) = &fields.server_type {
            set_mcp_alias(object, "server_type", "serverType", json!(server_type));
        }
        if !tools.is_empty() {
            set_mcp_alias(object, "enabled_tools", "enabledTools", json!(tools));
        }
        if let Some(description) = &fields.description {
            object.insert("description".to_string(), json!(description));
        }
        if !fields.tags.is_empty() {
            object.insert("tags".to_string(), json!(fields.tags));
        }
        if let Some(timeout) = fields.timeout {
            object.insert("timeout".to_string(), json!(timeout));
        }
    }
    write_mcp_config_flags(
        &mut body,
        fields.command.as_ref(),
        &fields.args,
        fields.url.as_ref(),
    )?;
    Ok(body)
}

fn mcp_update_has_changes(fields: &McpUpdateFields) -> bool {
    fields.json_body.is_some()
        || fields.name.is_some()
        || fields.server_type.is_some()
        || fields.command.is_some()
        || !fields.args.is_empty()
        || fields.url.is_some()
        || !fields.tools.is_empty()
        || fields.clear_tools
        || fields.description.is_some()
        || !fields.tags.is_empty()
        || fields.clear_tags
        || fields.timeout.is_some()
        || fields.clear_timeout
}

/// `--json-body` is the base object; explicit flags override matching fields.
/// Without a body and without any flag the request is a guaranteed 400, so it
/// fails locally as a usage error (exit 2) before reading discovery or connecting.
/// An empty final object (for example `--json-body {}`) is the same guaranteed
/// 400, so it is rejected locally too.
fn mcp_update_body(fields: &McpUpdateFields) -> Result<Value, Failure> {
    if !mcp_update_has_changes(fields) {
        return Err(Failure::Usage(
            "mcp update needs --json-body or at least one field flag".to_string(),
        ));
    }
    let tools = normalize_cli_tool_values(&fields.tools, "--tool")?;
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    {
        let object = body.as_object_mut().expect("body is an object");
        if let Some(name) = &fields.name {
            object.insert("name".to_string(), json!(name));
        }
        if let Some(server_type) = &fields.server_type {
            set_mcp_alias(object, "server_type", "serverType", json!(server_type));
        }
        if !tools.is_empty() {
            set_mcp_alias(object, "enabled_tools", "enabledTools", json!(tools));
        } else if fields.clear_tools {
            set_mcp_alias(object, "enabled_tools", "enabledTools", json!([]));
        }
        if let Some(description) = &fields.description {
            object.insert("description".to_string(), json!(description));
        }
        if !fields.tags.is_empty() {
            object.insert("tags".to_string(), json!(fields.tags));
        } else if fields.clear_tags {
            object.insert("tags".to_string(), json!([]));
        }
        if let Some(timeout) = fields.timeout {
            object.insert("timeout".to_string(), json!(timeout));
        } else if fields.clear_timeout {
            object.insert("timeout".to_string(), Value::Null);
        }
    }
    write_mcp_config_flags(
        &mut body,
        fields.command.as_ref(),
        &fields.args,
        fields.url.as_ref(),
    )?;
    if body.as_object().is_some_and(|map| map.is_empty()) {
        return Err(Failure::Usage(
            "Provide at least one field to update".to_string(),
        ));
    }
    Ok(body)
}

fn run_mcp(cli: &Cli, command: &McpCommand) -> Result<Value, Failure> {
    let timeout = mcp_command_timeout(command, cli.timeout);
    match command {
        McpCommand::List => {
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Get, "/v1/mcp/servers", None)?
                .body)
        }
        McpCommand::Get { id } => {
            ensure_mcp_id(id)?;
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Get, &mcp_server_path(id), None)?
                .body)
        }
        McpCommand::Tools => {
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client.request(Method::Get, "/v1/mcp/tools", None)?.body)
        }
        McpCommand::Create { fields } => {
            let body = mcp_create_body(fields)?;
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Post, "/v1/mcp/servers", Some(&body))?
                .body)
        }
        McpCommand::Update { id, fields } => {
            ensure_mcp_id(id)?;
            let body = mcp_update_body(fields)?;
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Patch, &mcp_server_path(id), Some(&body))?
                .body)
        }
        McpCommand::Delete { id } => {
            ensure_mcp_id(id)?;
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Delete, &mcp_server_path(id), None)?
                .body)
        }
        McpCommand::EnableTool { id, tool } => {
            ensure_mcp_id(id)?;
            let tool = normalize_cli_tool(tool, "--tool")?;
            let client = connect_with_timeout(cli, timeout)?;
            let body = json!({ "enabled": true });
            Ok(client
                .request(
                    Method::Put,
                    &mcp_server_tool_path(id, &tool),
                    Some(&body),
                )?
                .body)
        }
        McpCommand::DisableTool { id, tool } => {
            ensure_mcp_id(id)?;
            let tool = normalize_cli_tool(tool, "--tool")?;
            let client = connect_with_timeout(cli, timeout)?;
            let body = json!({ "enabled": false });
            Ok(client
                .request(
                    Method::Put,
                    &mcp_server_tool_path(id, &tool),
                    Some(&body),
                )?
                .body)
        }
        McpCommand::Enable {
            id,
            restore_previous,
            tool,
        } => {
            ensure_mcp_id(id)?;
            let tools = normalize_cli_tool_values(tool, "--tool")?;
            let mut body = Map::new();
            if *restore_previous {
                body.insert("restorePrevious".to_string(), json!(true));
            }
            if !tools.is_empty() {
                body.insert("tools".to_string(), json!(tools));
            }
            let client = connect_with_timeout(cli, timeout)?;
            let body = Value::Object(body);
            Ok(client
                .request(Method::Post, &mcp_server_action_path(id, "enable"), Some(&body))?
                .body)
        }
        McpCommand::Disable { id } => {
            ensure_mcp_id(id)?;
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(
                    Method::Post,
                    &mcp_server_action_path(id, "disable"),
                    Some(&json!({})),
                )?
                .body)
        }
        McpCommand::Sync { tool } => {
            let tool = match tool {
                Some(raw) => Some(normalize_cli_tool(raw, "--tool")?),
                None => None,
            };
            let body = match &tool {
                Some(tool) => json!({ "tool": tool }),
                None => json!({}),
            };
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client
                .request(Method::Post, "/v1/mcp/sync", Some(&body))?
                .body)
        }
        McpCommand::Scan => {
            let client = connect_with_timeout(cli, timeout)?;
            Ok(client.request(Method::Get, "/v1/mcp/scan", None)?.body)
        }
        McpCommand::Import {
            tool,
            target_tool,
            no_follow_cc_switch_marks,
        } => {
            let source = normalize_cli_tool(tool, "--tool")?;
            let tools = normalize_cli_tool_values(target_tool, "--target-tool")?;
            let mut body = Map::new();
            body.insert("toolKey".to_string(), json!(source));
            if !tools.is_empty() {
                body.insert("enabledTools".to_string(), json!(tools));
            }
            if *no_follow_cc_switch_marks {
                body.insert("followCcSwitchMarks".to_string(), json!(false));
            }
            let client = connect_with_timeout(cli, timeout)?;
            let body = Value::Object(body);
            Ok(client
                .request(Method::Post, "/v1/mcp/import", Some(&body))?
                .body)
        }
    }
}

fn pricing_list_path(query: Option<&str>) -> String {
    match query.map(str::trim).filter(|value| !value.is_empty()) {
        Some(query) => format!("/v1/gateway/pricing?query={}", encode_query(query)),
        None => "/v1/gateway/pricing".to_string(),
    }
}

fn pricing_resolve_path(model_id: &str) -> String {
    format!(
        "/v1/gateway/pricing/resolve?model={}",
        encode_query(model_id)
    )
}

fn pricing_delete_path(model_id: &str) -> String {
    format!("/v1/gateway/pricing?model={}", encode_query(model_id))
}

/// `--json-body` is the base object; explicit flags override the same stored
/// field. Without either a body or `--model-id` the request would be a
/// guaranteed 400, so it fails locally as a usage error (exit 2).
fn pricing_body(
    model_id: Option<&str>,
    display_name: Option<&str>,
    input: Option<&str>,
    output: Option<&str>,
    cache_read: Option<&str>,
    cache_write: Option<&str>,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    if json_body.is_none() && model_id.is_none() {
        return Err(Failure::Usage(
            "pricing set needs --model-id or a 'model_id' in --json-body".to_string(),
        ));
    }
    let mut body = optional_json_object(json_body)?;
    if let Some(value) = model_id {
        body["model_id"] = json!(value);
    }
    if let Some(value) = display_name {
        body["display_name"] = json!(value);
    }
    if let Some(value) = input {
        body["input_cost_per_million"] = json!(value);
    }
    if let Some(value) = output {
        body["output_cost_per_million"] = json!(value);
    }
    if let Some(value) = cache_read {
        body["cache_read_cost_per_million"] = json!(value);
    }
    if let Some(value) = cache_write {
        body["cache_creation_cost_per_million"] = json!(value);
    }
    Ok(body)
}

fn run_route(cli: &Cli, command: &RouteCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        RouteCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/model-routes", None)?
            .body),
        RouteCommand::Get { id } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/plugins/model-routes/{}", encode_segment(id)),
                None,
            )?
            .body),
        RouteCommand::Create { fields } => {
            let body = route_body(fields)?;
            if body
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none()
            {
                return Err(Failure::Usage(
                    "route create needs --model-id or a 'modelId' in --json-body".to_string(),
                ));
            }
            Ok(client
                .request(Method::Post, "/v1/plugins/model-routes", Some(&body))?
                .body)
        }
        RouteCommand::Update { id, fields } => {
            let body = route_body(fields)?;
            Ok(client
                .request(
                    Method::Put,
                    &format!("/v1/plugins/model-routes/{}", encode_segment(id)),
                    Some(&body),
                )?
                .body)
        }
        RouteCommand::Enable { id } => Ok(client
            .request(
                Method::Post,
                &format!("/v1/plugins/model-routes/{}/enable", encode_segment(id)),
                Some(&json!({})),
            )?
            .body),
        RouteCommand::Disable { id } => Ok(client
            .request(
                Method::Post,
                &format!("/v1/plugins/model-routes/{}/disable", encode_segment(id)),
                Some(&json!({})),
            )?
            .body),
        RouteCommand::Delete { id } => Ok(client
            .request(
                Method::Delete,
                &format!("/v1/plugins/model-routes/{}", encode_segment(id)),
                None,
            )?
            .body),
        RouteCommand::Import {
            json_body,
            merge_existing,
        } => {
            let text = read_source(json_body)?;
            let parsed: Value = serde_json::from_str(&text).map_err(|error| {
                Failure::Usage(format!("--json-body is not valid JSON: {error}"))
            })?;
            let body = route_import_body(parsed, *merge_existing)?;
            Ok(client
                .request(Method::Post, "/v1/plugins/model-routes/import", Some(&body))?
                .body)
        }
        RouteCommand::SetWhen {
            id,
            target,
            enabled,
            logic,
            conditions,
            clear,
            json_body,
        } => {
            let body = route_set_when_body(
                *enabled,
                logic.as_deref(),
                conditions,
                *clear,
                json_body.as_deref(),
            )?;
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/model-routes/{}/targets/{}/when",
                        encode_segment(id),
                        encode_segment(target)
                    ),
                    Some(&body),
                )?
                .body)
        }
        RouteCommand::Settings {
            strategy,
            sticky_mode,
            sticky_ttl,
            json_body,
        } => {
            let patch =
                route_settings_patch(strategy, sticky_mode, sticky_ttl, json_body)?;
            // Only a bare `route settings` is a read. An explicit `--json-body`
            // (even `{}`) is a write and lets the server report the empty patch.
            let empty_without_body = json_body.is_none()
                && patch.as_object().is_some_and(|object| object.is_empty());
            if empty_without_body {
                Ok(client
                    .request(Method::Get, "/v1/plugins/model-router/settings", None)?
                    .body)
            } else {
                Ok(client
                    .request(
                        Method::Put,
                        "/v1/plugins/model-router/settings",
                        Some(&patch),
                    )?
                    .body)
            }
        }
        RouteCommand::StickyList { model } => {
            if let Some(model) = model {
                require_non_empty(model, "model id")?;
            }
            let path = sticky_list_path(model.as_deref());
            Ok(client.request(Method::Get, &path, None)?.body)
        }
        RouteCommand::StickyRebind {
            session,
            model,
            target,
        } => {
            let body = sticky_rebind_body(session, model, target)?;
            Ok(client
                .request(
                    Method::Post,
                    "/v1/plugins/model-router/sticky/rebind",
                    Some(&body),
                )?
                .body)
        }
        RouteCommand::StickyDelete { session, model } => {
            let body = sticky_delete_body(session, model)?;
            Ok(client
                .request(
                    Method::Post,
                    "/v1/plugins/model-router/sticky/delete",
                    Some(&body),
                )?
                .body)
        }
        RouteCommand::StickyClear { model } => {
            let body = sticky_clear_body(model.as_deref())?;
            Ok(client
                .request(
                    Method::Post,
                    "/v1/plugins/model-router/sticky/clear",
                    Some(&body),
                )?
                .body)
        }
    }
}

fn run_channel(cli: &Cli, command: &ChannelCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        ChannelCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/custom-channels", None)?
            .body),
        ChannelCommand::Get { id } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/plugins/custom-channels/{}", encode_segment(id)),
                None,
            )?
            .body),
        ChannelCommand::Create { fields } => {
            let body = channel_body(fields)?;
            ensure_channel_create_fields(&body)?;
            Ok(client
                .request(Method::Post, "/v1/plugins/custom-channels", Some(&body))?
                .body)
        }
        ChannelCommand::Update { id, fields } => {
            let body = channel_body(fields)?;
            Ok(client
                .request(
                    Method::Patch,
                    &format!("/v1/plugins/custom-channels/{}", encode_segment(id)),
                    Some(&body),
                )?
                .body)
        }
        ChannelCommand::Delete { id } => Ok(client
            .request(
                Method::Delete,
                &format!("/v1/plugins/custom-channels/{}", encode_segment(id)),
                None,
            )?
            .body),
        ChannelCommand::FetchModels { id } => Ok(client
            .request(
                Method::Post,
                &format!(
                    "/v1/plugins/custom-channels/{}/fetch-models",
                    encode_segment(id)
                ),
                Some(&json!({})),
            )?
            .body),
        ChannelCommand::DetectEndpoints { id, model } => {
            let body = match model {
                None => json!({}),
                Some(model) => {
                    let model = model.trim();
                    if model.is_empty() {
                        return Err(Failure::Usage(
                            "channel detect-endpoints needs a non-empty --model".to_string(),
                        ));
                    }
                    json!({ "model": model })
                }
            };
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/plugins/custom-channels/{}/detect-endpoints",
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ChannelCommand::Test { id, model, api_id } => {
            if model.trim().is_empty() {
                return Err(Failure::Usage(
                    "channel test needs a non-empty --model".to_string(),
                ));
            }
            let body = json!({ "modelId": model, "apiId": api_id });
            Ok(client
                .request(
                    Method::Post,
                    &format!("/v1/plugins/custom-channels/{}/test", encode_segment(id)),
                    Some(&body),
                )?
                .body)
        }
        ChannelCommand::UsageTemplates => Ok(client
            .request(
                Method::Get,
                "/v1/plugins/custom-channels/usage-templates",
                None,
            )?
            .body),
        ChannelCommand::Quotas => Ok(client
            .request(Method::Get, "/v1/plugins/custom-channels/quotas", None)?
            .body),
        ChannelCommand::UsageConfig {
            id,
            json_body,
            file,
        } => {
            let body = channel_usage_config_body(json_body.as_deref(), file.as_deref())?;
            Ok(client
                .request(
                    Method::Put,
                    &format!(
                        "/v1/plugins/custom-channels/{}/usage-config",
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ChannelCommand::RefreshUsage { id, key_ref } => {
            let body = channel_refresh_usage_body(key_ref.as_deref())?;
            Ok(client
                .request(
                    Method::Post,
                    &format!(
                        "/v1/plugins/custom-channels/{}/refresh-usage",
                        encode_segment(id)
                    ),
                    Some(&body),
                )?
                .body)
        }
        ChannelCommand::DetectUsage { id } => Ok(client
            .request(
                Method::Post,
                &format!(
                    "/v1/plugins/custom-channels/{}/detect-usage",
                    encode_segment(id)
                ),
                Some(&json!({})),
            )?
            .body),
    }
}

/// Parses the `channel usage-config` patch body.
///
/// `--json-body` accepts a file path, `-` for stdin, or inline JSON; `--file`
/// is the explicit file-only alias. Both must produce a JSON object.
fn channel_usage_config_body(
    json_body: Option<&str>,
    file: Option<&str>,
) -> Result<Value, Failure> {
    reject_shared_stdin(file, json_body)?;
    let (flag, source) = match (json_body, file) {
        (Some(source), _) => ("--json-body", source),
        (None, Some(source)) => ("--file", source),
        (None, None) => {
            return Err(Failure::Usage(
                "channel usage-config requires --json-body or --file".to_string(),
            ))
        }
    };
    let trimmed = source.trim();
    let inline = trimmed.starts_with('{') || trimmed.starts_with('[');
    let text = if source == "-" || !inline {
        read_source(source)?
    } else {
        trimmed.to_string()
    };
    parse_json_object(&text, flag)
}

/// Builds the optional body for `channel refresh-usage`.
fn channel_refresh_usage_body(key_ref: Option<&str>) -> Result<Value, Failure> {
    match key_ref {
        None => Ok(json!({})),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(Failure::Usage(
                    "channel refresh-usage needs a non-empty --key-ref".to_string(),
                ));
            }
            Ok(json!({ "keyRef": trimmed }))
        }
    }
}

fn run_persona(cli: &Cli, command: &PersonaCommand) -> Result<Value, Failure> {
    let client = connect(cli)?;
    match command {
        PersonaCommand::List => Ok(client
            .request(Method::Get, "/v1/plugins/personas", None)?
            .body),
        PersonaCommand::Get { id } => Ok(client
            .request(
                Method::Get,
                &format!("/v1/plugins/personas/{}", encode_segment(id)),
                None,
            )?
            .body),
        PersonaCommand::Create { fields } => {
            let body = persona_create_body(fields)?;
            Ok(client
                .request(Method::Post, "/v1/plugins/personas", Some(&body))?
                .body)
        }
        PersonaCommand::Update { id, fields } => {
            let body = persona_update_body(fields)?;
            Ok(client
                .request(
                    Method::Put,
                    &format!("/v1/plugins/personas/{}", encode_segment(id)),
                    Some(&body),
                )?
                .body)
        }
        PersonaCommand::Delete { id } => Ok(client
            .request(
                Method::Delete,
                &format!("/v1/plugins/personas/{}", encode_segment(id)),
                None,
            )?
            .body),
        PersonaCommand::Use { id, no_enable } => {
            let mut body = json!({ "activePersonaId": id });
            if !no_enable {
                body["enabled"] = json!(true);
            }
            Ok(client
                .request(Method::Put, "/v1/plugins/persona-settings", Some(&body))?
                .body)
        }
        PersonaCommand::Mode { mode } => {
            let body = json!({ "defaultMode": persona_mode_value(*mode) });
            Ok(client
                .request(Method::Put, "/v1/plugins/persona-settings", Some(&body))?
                .body)
        }
        PersonaCommand::Enable => Ok(client
            .request(
                Method::Put,
                "/v1/plugins/persona-settings",
                Some(&json!({ "enabled": true })),
            )?
            .body),
        PersonaCommand::Disable => Ok(client
            .request(
                Method::Put,
                "/v1/plugins/persona-settings",
                Some(&json!({ "enabled": false })),
            )?
            .body),
        PersonaCommand::Settings { fields } => {
            let patch = persona_settings_patch(fields)?;
            // Only a bare `persona settings` is a read. An explicit
            // `--json-body` (even `{}`) is a write and lets the server report
            // the empty patch.
            let empty_without_body =
                fields.json_body.is_none() && patch.as_object().is_some_and(|object| object.is_empty());
            if empty_without_body {
                Ok(client
                    .request(Method::Get, "/v1/plugins/persona-settings", None)?
                    .body)
            } else {
                Ok(client
                    .request(Method::Put, "/v1/plugins/persona-settings", Some(&patch))?
                    .body)
            }
        }
        PersonaCommand::Import { fields } => {
            let body = persona_import_body(fields)?;
            Ok(client
                .request(Method::Post, "/v1/plugins/personas/import", Some(&body))?
                .body)
        }
        PersonaCommand::Push { id, cli_keys } => {
            let cli_keys = cli_keys
                .iter()
                .map(|key| key.trim())
                .filter(|key| !key.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            if cli_keys.is_empty() {
                return Err(Failure::Usage(
                    "persona push needs at least one non-empty --cli key".to_string(),
                ));
            }
            let body = json!({ "cliKeys": cli_keys });
            Ok(client
                .request(
                    Method::Post,
                    &format!("/v1/plugins/personas/{}/push", encode_segment(id)),
                    Some(&body),
                )?
                .body)
        }
        PersonaCommand::Targets { kind } => {
            let target = match kind {
                PersonaTargetKind::Gateway => "gateway",
                PersonaTargetKind::Prompt => "prompt",
            };
            Ok(client
                .request(
                    Method::Get,
                    &format!("/v1/plugins/personas/targets/{target}"),
                    None,
                )?
                .body)
        }
    }
}

fn persona_mode_value(mode: PersonaMode) -> &'static str {
    match mode {
        PersonaMode::Replace => "replace",
        PersonaMode::Strict => "strict",
        PersonaMode::Append => "append",
        PersonaMode::Off => "off",
    }
}

fn persona_append_position_value(position: PersonaAppendPosition) -> &'static str {
    match position {
        PersonaAppendPosition::Prepend => "prepend",
        PersonaAppendPosition::Append => "append",
    }
}

fn persona_scope_mode_value(mode: PersonaScopeMode) -> &'static str {
    match mode {
        PersonaScopeMode::All => "all",
        PersonaScopeMode::Include => "include",
        PersonaScopeMode::Exclude => "exclude",
    }
}

fn reject_shared_stdin(file: Option<&str>, json_body: Option<&str>) -> Result<(), Failure> {
    if file == Some("-") && json_body == Some("-") {
        return Err(Failure::Usage(
            "--file - cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    Ok(())
}

fn persona_create_body(fields: &PersonaCreateFields) -> Result<Value, Failure> {
    reject_shared_stdin(fields.file.as_deref(), fields.json_body.as_deref())?;
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    body["id"] = json!(fields.id);
    body["name"] = json!(fields.name);
    if let Some(description) = &fields.description {
        body["description"] = json!(description);
    }
    if let Some(harness) = &fields.harness {
        body["harness"] = json!(split_csv_list(harness));
    }
    if let Some(model) = &fields.model {
        body["model"] = json!(split_csv_list(model));
    }
    if let Some(order) = fields.order {
        body["sortOrder"] = json!(order);
    }
    apply_persona_body(
        &mut body,
        fields.body.as_deref(),
        fields.file.as_deref(),
        fields.json_body.as_deref(),
    )?;
    if body
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
    {
        return Err(Failure::Usage(
            "persona create requires --body, --file or a non-empty 'body' in --json-body"
                .to_string(),
        ));
    }
    Ok(body)
}

fn persona_update_body(fields: &PersonaUpdateFields) -> Result<Value, Failure> {
    reject_shared_stdin(fields.file.as_deref(), fields.json_body.as_deref())?;
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    let mut changed = fields.json_body.is_some();
    if let Some(name) = &fields.name {
        body["name"] = json!(name);
        changed = true;
    }
    if let Some(description) = &fields.description {
        body["description"] = json!(description);
        changed = true;
    }
    if let Some(harness) = &fields.harness {
        body["harness"] = json!(split_csv_list(harness));
        changed = true;
    }
    if let Some(model) = &fields.model {
        body["model"] = json!(split_csv_list(model));
        changed = true;
    }
    if let Some(order) = fields.order {
        body["sortOrder"] = json!(order);
        changed = true;
    }
    if fields.body.is_some() || fields.file.is_some() {
        apply_persona_body(
            &mut body,
            fields.body.as_deref(),
            fields.file.as_deref(),
            fields.json_body.as_deref(),
        )?;
        changed = true;
    }
    if !changed {
        return Err(Failure::Usage(
            "persona update needs --name, --description, --body/--file or --json-body".to_string(),
        ));
    }
    Ok(body)
}

fn apply_persona_body(
    body: &mut Value,
    text: Option<&str>,
    file: Option<&str>,
    json_body: Option<&str>,
) -> Result<(), Failure> {
    if let Some(file) = file {
        if file == "-" && json_body == Some("-") {
            return Err(Failure::Usage(
                "--file - cannot be combined with --json-body - (both read stdin)".to_string(),
            ));
        }
        body["body"] = json!(read_source(file)?);
    } else if let Some(text) = text {
        body["body"] = json!(text);
    }
    Ok(())
}

fn persona_settings_patch(fields: &PersonaSettingsFields) -> Result<Value, Failure> {
    let mut patch = optional_json_object(fields.json_body.as_deref())?;
    if let Some(enabled) = fields.enabled {
        patch["enabled"] = json!(enabled);
    }
    if let Some(active) = &fields.active {
        patch["activePersonaId"] = json!(active);
    }
    if let Some(target) = fields.apply_target {
        patch["applyTarget"] = json!(target.as_api_str());
    }
    if let Some(clis) = &fields.sync_prompt_clis {
        patch["syncPromptClis"] = json!(split_csv_list(clis));
    }
    if let Some(mode) = fields.mode {
        patch["defaultMode"] = json!(persona_mode_value(mode));
    }
    if let Some(position) = fields.append_position {
        patch["appendPosition"] = json!(persona_append_position_value(position));
    }
    if let Some(scope) = fields.scope_mode {
        patch["scopeMode"] = json!(persona_scope_mode_value(scope));
    }
    if let Some(targets) = &fields.scope_targets {
        patch["scopeTargets"] = json!(split_csv_list(targets));
    }
    if let Some(skip) = fields.skip_subagents {
        patch["skipSubagents"] = json!(skip);
    }
    if let Some(show) = fields.show_in_tray {
        patch["showInTray"] = json!(show);
    }
    if let Some(mirror) = &fields.github_mirror {
        patch["githubMirror"] = json!(mirror);
    }
    Ok(patch)
}

fn split_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn persona_import_body(fields: &PersonaImportFields) -> Result<Value, Failure> {
    let mut body = json!({ "kind": fields.kind.as_api_str() });
    if let Some(source) = &fields.source {
        body["source"] = json!(source);
    }
    if let Some(dir) = &fields.dir {
        body["dirPath"] = json!(dir);
    }
    if let Some(file) = &fields.file {
        body["rawMarkdown"] = json!(read_source(file)?);
    }
    if let Some(id) = &fields.id {
        body["id"] = json!(id);
    }
    if let Some(name) = &fields.name {
        body["name"] = json!(name);
    }
    if let Some(mirror) = &fields.mirror {
        body["mirror"] = json!(mirror);
    }
    if let Some(overwrite) = fields.overwrite {
        body["overwrite"] = json!(overwrite);
    }
    if fields.clear_mirror {
        body["clearMirror"] = json!(true);
    }
    Ok(body)
}

fn route_body(fields: &RouteFields) -> Result<Value, Failure> {
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    if let Some(value) = &fields.model_id {
        body["modelId"] = json!(value);
    }
    if let Some(value) = &fields.display_name {
        body["displayName"] = json!(value);
    }
    if let Some(value) = &fields.developer {
        body["developer"] = json!(value);
    }
    if let Some(value) = &fields.model_type {
        body["modelType"] = json!(value);
    }
    if let Some(value) = &fields.remark {
        body["remark"] = json!(value);
    }
    if let Some(value) = &fields.strategy {
        body["loadBalancerStrategy"] = json!(value);
    }
    if let Some(value) = &fields.sticky_mode {
        body["stickyMode"] = json!(value);
    }
    if let Some(value) = fields.enabled {
        body["enabled"] = json!(value);
    }
    Ok(body)
}

fn route_import_body(parsed: Value, merge_existing: bool) -> Result<Value, Failure> {
    match parsed {
        Value::Array(items) => Ok(json!({
            "items": items,
            "mergeExisting": merge_existing,
        })),
        Value::Object(mut object) => {
            if merge_existing {
                object.insert("mergeExisting".to_string(), Value::Bool(true));
            }
            Ok(Value::Object(object))
        }
        _ => Err(Failure::Usage(
            "--json-body must contain a JSON array or object".to_string(),
        )),
    }
}

fn route_set_when_body(
    enabled: Option<bool>,
    logic: Option<&str>,
    conditions: &[String],
    clear: bool,
    json_body: Option<&str>,
) -> Result<Value, Failure> {
    let parsed_body = match json_body {
        Some(source) => Some(parse_route_when_json(source)?),
        None => None,
    };
    build_route_set_when_body(parsed_body, enabled, logic, conditions, clear)
}

fn parse_route_when_json(source: &str) -> Result<Value, Failure> {
    let text = read_source(source)?;
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|error| Failure::Usage(format!("--json-body is not valid JSON: {error}")))?;
    if !parsed.is_object() {
        return Err(Failure::Usage(
            "--json-body must contain a JSON object".to_string(),
        ));
    }
    Ok(parsed)
}

/// Builds `{ "when": ... }` for `route set-when`.
///
/// `--json-body` accepts either a full `{ "when": {...} }` wrapper or a bare
/// `when` object; `--enabled` overrides `when.enabled` in both forms.
fn build_route_set_when_body(
    parsed_body: Option<Value>,
    enabled: Option<bool>,
    logic: Option<&str>,
    conditions: &[String],
    clear: bool,
) -> Result<Value, Failure> {
    if clear {
        return Ok(json!({ "when": null }));
    }
    if let Some(parsed) = parsed_body {
        let object = parsed.as_object().expect("parse_route_when_json checked");
        let when = object.get("when").cloned().unwrap_or(parsed);
        let when = apply_when_enabled_override(when, enabled)?;
        return Ok(json!({ "when": when }));
    }
    if conditions.is_empty() {
        return Err(Failure::Usage(
            "route set-when needs --clear, --json-body or at least one --cond".to_string(),
        ));
    }
    let mut leaves = Vec::with_capacity(conditions.len());
    for raw in conditions {
        leaves.push(parse_route_condition(raw)?);
    }
    Ok(json!({
        "when": {
            "enabled": enabled.unwrap_or(true),
            "condition": {
                "type": "group",
                "logic": logic.unwrap_or("and"),
                "conditions": leaves,
            },
        }
    }))
}

fn apply_when_enabled_override(when: Value, enabled: Option<bool>) -> Result<Value, Failure> {
    match when {
        Value::Object(mut object) => {
            if let Some(enabled) = enabled {
                object.insert("enabled".to_string(), Value::Bool(enabled));
            }
            Ok(Value::Object(object))
        }
        Value::Null => match enabled {
            Some(enabled) => Ok(json!({ "enabled": enabled })),
            None => Ok(Value::Null),
        },
        _ => Err(Failure::Usage(
            "--json-body 'when' must be a JSON object or null".to_string(),
        )),
    }
}

/// Parses one repeatable `--cond <field>:<op>:<value>` leaf.
///
/// `splitn(3, ':')` keeps colons inside the value, which is required for
/// `daily_time:within:22:00-06:00` and header values such as `claude/1.0`.
fn parse_route_condition(raw: &str) -> Result<Value, Failure> {
    let mut parts = raw.splitn(3, ':');
    let field = parts.next().unwrap_or_default().trim();
    let operator = parts.next().unwrap_or_default().trim();
    let raw_value = parts.next().unwrap_or_default();
    if field.is_empty() || operator.is_empty() || raw_value.trim().is_empty() {
        return Err(Failure::Usage(format!(
            "--cond '{raw}' must use <field>:<operator>:<value>"
        )));
    }
    let field_lower = field.to_ascii_lowercase();
    let canonical_field = if let Some(rest) = field_lower
        .starts_with("request_header.")
        .then(|| &field["request_header.".len()..])
    {
        format!("request_header.{rest}")
    } else {
        field_lower.clone()
    };
    let value = match field_lower.as_str() {
        "prompt_tokens" => {
            let number: u64 = raw_value.trim().parse().map_err(|_| {
                Failure::Usage(format!(
                    "--cond '{raw}' prompt_tokens value must be a non-negative integer"
                ))
            })?;
            json!(number)
        }
        "stream" | "has_image" | "has_video" | "has_document" | "has_audio" => {
            let flag = match raw_value.trim().to_ascii_lowercase().as_str() {
                "true" => true,
                "false" => false,
                _ => {
                    return Err(Failure::Usage(format!(
                        "--cond '{raw}' {field_lower} value must be true or false"
                    )))
                }
            };
            json!(flag)
        }
        _ => json!(raw_value),
    };
    Ok(json!({
        "type": "condition",
        "field": canonical_field,
        "operator": operator,
        "value": value,
    }))
}

fn route_settings_patch(
    strategy: &Option<String>,
    sticky_mode: &Option<String>,
    sticky_ttl: &Option<u64>,
    json_body: &Option<String>,
) -> Result<Value, Failure> {
    let mut patch = optional_json_object(json_body.as_deref())?;
    if let Some(value) = strategy {
        patch["loadBalancerStrategy"] = json!(value);
    }
    if let Some(value) = sticky_mode {
        patch["stickyMode"] = json!(value);
    }
    if let Some(value) = sticky_ttl {
        patch["stickyTtlSecs"] = json!(value);
    }
    Ok(patch)
}

fn sticky_list_path(model: Option<&str>) -> String {
    match model.map(str::trim).filter(|value| !value.is_empty()) {
        Some(model) => format!(
            "/v1/plugins/model-router/sticky?modelId={}",
            encode_query(model)
        ),
        None => "/v1/plugins/model-router/sticky".to_string(),
    }
}

fn sticky_rebind_body(session: &str, model: &str, target: &str) -> Result<Value, Failure> {
    let session = require_non_empty(session, "session key")?;
    let model = require_non_empty(model, "model id")?;
    let target = require_non_empty(target, "target id")?;
    Ok(json!({
        "sessionKey": session,
        "modelId": model,
        "targetId": target,
    }))
}

fn sticky_delete_body(session: &str, model: &str) -> Result<Value, Failure> {
    let session = require_non_empty(session, "session key")?;
    let model = require_non_empty(model, "model id")?;
    Ok(json!({
        "sessionKey": session,
        "modelId": model,
    }))
}

fn sticky_clear_body(model: Option<&str>) -> Result<Value, Failure> {
    match model {
        Some(model) => {
            let model = require_non_empty(model, "model id")?;
            Ok(json!({ "modelId": model }))
        }
        None => Ok(json!({})),
    }
}

/// Parse one repeatable `--endpoint <protocol>[@<baseUrl>][=<path>]` spec.
///
/// The earliest `@` or `=` splits the protocol; an `=` first keeps the rest
/// (including any later `@` or `=`) verbatim as the path so query strings
/// survive. Protocol whitelist and URL/path validation stay in the backend.
fn parse_channel_endpoint_spec(raw: &str) -> Result<Value, Failure> {
    let spec = raw.trim();
    if spec.is_empty() {
        return Err(Failure::Usage(
            "--endpoint requires a non-empty <protocol>[@<baseUrl>][=<path>] spec".to_string(),
        ));
    }
    let at = spec.find('@');
    let eq = spec.find('=');
    let (protocol, base_url, path, has_at, has_eq) = match (at, eq) {
        (Some(at), Some(eq)) if at < eq => {
            let rest = &spec[at + 1..];
            match rest.find('=') {
                Some(eq) => (&spec[..at], &rest[..eq], &rest[eq + 1..], true, true),
                None => (&spec[..at], rest, "", true, false),
            }
        }
        (Some(at), None) => (&spec[..at], &spec[at + 1..], "", true, false),
        (_, Some(eq)) => (&spec[..eq], "", &spec[eq + 1..], false, true),
        (None, None) => (spec, "", "", false, false),
    };
    let protocol = protocol.trim();
    let base_url = base_url.trim();
    let path = path.trim();
    if protocol.is_empty() {
        return Err(Failure::Usage(format!(
            "--endpoint '{raw}' requires a non-empty protocol (<protocol>[@<baseUrl>][=<path>])"
        )));
    }
    if has_at && base_url.is_empty() {
        return Err(Failure::Usage(format!(
            "--endpoint '{raw}' has an empty baseUrl after '@'"
        )));
    }
    if has_eq && path.is_empty() {
        return Err(Failure::Usage(format!(
            "--endpoint '{raw}' has an empty path after '='"
        )));
    }
    Ok(json!({
        "protocol": protocol,
        "baseUrl": base_url,
        "path": path,
    }))
}

fn channel_body(fields: &ChannelFields) -> Result<Value, Failure> {
    if fields.api_key_stdin && fields.json_body.as_deref() == Some("-") {
        return Err(Failure::Usage(
            "--api-key-stdin cannot be combined with --json-body - (both read stdin)".to_string(),
        ));
    }
    let mut body = optional_json_object(fields.json_body.as_deref())?;
    if let Some(value) = &fields.name {
        body["name"] = json!(value);
    }
    if let Some(value) = &fields.protocol {
        body["protocol"] = json!(value);
    }
    if let Some(value) = &fields.base_url {
        body["baseUrl"] = json!(value);
    }
    if let Some(value) = &fields.key_strategy {
        body["keyStrategy"] = json!(value);
    }
    if let Some(value) = &fields.remark {
        body["remark"] = json!(value);
    }
    if let Some(value) = fields.enabled {
        body["enabled"] = json!(value);
    }
    if let Some(api_key) = read_channel_api_key(fields)? {
        body["apiKey"] = json!(api_key);
    }
    if fields.clear_tags {
        body["tags"] = json!([]);
    } else if !fields.tags.is_empty() {
        body["tags"] = json!(&fields.tags);
    }
    if fields.clear_endpoints {
        body["endpoints"] = json!([]);
    } else if !fields.endpoints.is_empty() {
        let parsed = fields
            .endpoints
            .iter()
            .map(|spec| parse_channel_endpoint_spec(spec))
            .collect::<Result<Vec<_>, _>>()?;
        body["endpoints"] = Value::Array(parsed);
    }
    Ok(body)
}

fn read_channel_api_key(fields: &ChannelFields) -> Result<Option<String>, Failure> {
    let value = if let Some(variable) = &fields.api_key_env {
        let value = std::env::var(variable)
            .map_err(|_| Failure::Usage(format!("Environment variable '{variable}' is not set")))?;
        Some(value)
    } else if fields.api_key_stdin {
        Some(read_stdin()?)
    } else {
        None
    };
    Ok(value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn ensure_channel_create_fields(body: &Value) -> Result<(), Failure> {
    let missing_message = || {
        Failure::Usage(
            "channel create requires 'name', 'protocol', 'baseUrl' and an API key \
             (flags, --api-key-env/--api-key-stdin, or --json-body)"
                .to_string(),
        )
    };
    for key in ["name", "protocol", "baseUrl"] {
        if body
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
        {
            return Err(missing_message());
        }
    }
    // The server accepts `apiKeys` as the initial key list on create.
    let has_single_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    let has_key_list = body.get("apiKeys").and_then(Value::as_array).is_some_and(|items| {
        items.iter().any(|item| {
            item.as_str()
                .map(str::trim)
                .is_some_and(|value| !value.is_empty())
        })
    });
    if !has_single_key && !has_key_list {
        return Err(missing_message());
    }
    Ok(())
}

fn read_json_object(source: &str, flag: &str) -> Result<Value, Failure> {
    let text = read_source(source)?;
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|error| Failure::Usage(format!("{flag} is not valid JSON: {error}")))?;
    if !parsed.is_object() {
        return Err(Failure::Usage(format!(
            "{flag} must contain a JSON object"
        )));
    }
    Ok(parsed)
}

fn optional_json_object(source: Option<&str>) -> Result<Value, Failure> {
    match source {
        Some(source) => read_json_object(source, "--json-body"),
        None => Ok(Value::Object(Map::new())),
    }
}

fn with_scope(path: String, scope: Option<&str>) -> String {
    match scope {
        Some(scope) if !scope.is_empty() => format!("{path}?scope={}", encode_query(scope)),
        _ => path,
    }
}

/// Registry values must match the desktop settings page
/// (`web/features/coding/plugins/utils/pluginFormatters.ts`).
const NPM_REGISTRY_OFFICIAL: &str = "https://registry.npmjs.org";
const NPM_REGISTRY_CHINA: &str = "https://registry.npmmirror.com";

/// Builds the partial settings body for `plugin settings`. An empty object
/// means the caller passed no edit flags; the command then reads instead of
/// writing, because the server rejects a PUT with no known field.
fn settings_patch(fields: &PluginSettingsFields) -> Result<Value, Failure> {
    let mut patch = match &fields.json_body {
        Some(source) => {
            let text = read_source(source)?;
            let parsed: Value = serde_json::from_str(&text).map_err(|error| {
                Failure::Usage(format!("--json-body is not valid JSON: {error}"))
            })?;
            if !parsed.is_object() {
                return Err(Failure::Usage(
                    "--json-body must contain a JSON object".to_string(),
                ));
            }
            parsed
        }
        None => Value::Object(Map::new()),
    };

    if let Some(path) = &fields.bun_path {
        patch["bunManualPath"] = json!(path);
    }
    if fields.clear_bun_path {
        patch["bunManualPath"] = json!("");
    }
    if let Some(path) = &fields.node_path {
        patch["readerRuntimes"] = json!({ "node": path });
    }
    if fields.clear_node_path {
        patch["readerRuntimes"] = json!({ "node": null });
    }
    if let Some(registry) = &fields.npm_registry {
        patch["npmRegistry"] = json!(registry);
    }
    if let Some(china_mirror) = fields.china_mirror {
        patch["npmRegistry"] = json!(if china_mirror {
            NPM_REGISTRY_CHINA
        } else {
            NPM_REGISTRY_OFFICIAL
        });
    }
    if let Some(follow_app_proxy) = fields.follow_app_proxy {
        patch["followAppProxy"] = json!(follow_app_proxy);
    }
    if let Some(auto_update) = fields.auto_update {
        patch["autoUpdateEnabled"] = json!(auto_update);
    }
    if let Some(auto_update_interval) = fields.auto_update_interval {
        patch["autoUpdateIntervalHours"] = json!(auto_update_interval);
    }
    if let Some(mb) = fields.reader_max_file_mb {
        patch["readerMaxFileSizeMb"] = json!(mb);
    }
    if let Some(secs) = fields.reader_job_timeout_secs {
        patch["readerJobTimeoutSecs"] = json!(secs);
    }
    if let Some(secs) = fields.reader_idle_timeout_secs {
        patch["readerIdleTimeoutSecs"] = json!(secs);
    }
    if let Some(host_idle_sleep) = fields.host_idle_sleep {
        patch["hostIdleSleepEnabled"] = json!(host_idle_sleep);
    }
    if let Some(minutes) = fields.host_idle_sleep_minutes {
        patch["hostIdleSleepMinutes"] = json!(minutes);
    }
    Ok(patch)
}

fn provider_body(fields: &ProviderFields) -> Result<Value, Failure> {
    let mut body = match &fields.json_body {
        Some(source) => {
            let text = read_source(source)?;
            let parsed: Value = serde_json::from_str(&text).map_err(|error| {
                Failure::Usage(format!("--json-body is not valid JSON: {error}"))
            })?;
            if !parsed.is_object() {
                return Err(Failure::Usage(
                    "--json-body must contain a JSON object".to_string(),
                ));
            }
            parsed
        }
        None => Value::Object(Map::new()),
    };

    if let Some(name) = &fields.name {
        body["name"] = json!(name);
    }
    if let Some(base_url) = &fields.base_url {
        body["baseUrl"] = json!(base_url);
    }
    if let Some(model) = &fields.model {
        body["model"] = json!(model);
    }
    if let Some(api_key) = read_api_key(fields)? {
        body["apiKey"] = json!(api_key);
    }
    if let Some(model_discovery) = fields.model_discovery {
        body["modelDiscoveryEnabled"] = json!(model_discovery);
    }
    Ok(body)
}

fn read_api_key(fields: &ProviderFields) -> Result<Option<String>, Failure> {
    let value = if let Some(variable) = &fields.api_key_env {
        let value = std::env::var(variable)
            .map_err(|_| Failure::Usage(format!("Environment variable '{variable}' is not set")))?;
        Some(value)
    } else if fields.api_key_stdin {
        Some(read_stdin()?)
    } else {
        None
    };
    Ok(value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn read_source(source: &str) -> Result<String, Failure> {
    if source == "-" {
        read_stdin()
    } else {
        std::fs::read_to_string(source)
            .map_err(|error| Failure::Usage(format!("Cannot read {source}: {error}")))
    }
}

fn read_stdin() -> Result<String, Failure> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| Failure::Usage(format!("Cannot read stdin: {error}")))?;
    Ok(text)
}

fn parse_json_object(raw: &str, flag: &str) -> Result<Value, Failure> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|error| Failure::Usage(format!("{flag} is not valid JSON: {error}")))?;
    if !value.is_object() {
        return Err(Failure::Usage(format!("{flag} must be a JSON object")));
    }
    Ok(value)
}

fn read_json_object_source(source: &str, flag: &str) -> Result<Value, Failure> {
    let text = read_source(source)?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| Failure::Usage(format!("{flag} is not valid JSON: {error}")))?;
    if !value.is_object() {
        return Err(Failure::Usage(format!(
            "{flag} must contain a JSON object"
        )));
    }
    Ok(value)
}

fn check_cli_key(raw: &str) -> Result<(), Failure> {
    let normalized = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let known = matches!(
        normalized.as_str(),
        "claudecode"
            | "claude"
            | "claude_code"
            | "claudedesktop"
            | "claude_desktop"
            | "codex"
            | "grok"
            | "kimi"
            | "geminicli"
            | "gemini_cli"
            | "gemini"
            | "opencode"
            | "open_code"
            | "openclaw"
            | "open_claw"
            | "pi"
            | "oh_my_pi"
            | "omp"
            | "omo_native"
            | "omo"
            | "hermes"
            | "dsh"
            | "zcode"
            | "workbuddy"
            | "codebuddy"
    );
    if known {
        Ok(())
    } else {
        Err(Failure::Usage(format!(
            "Unknown CLI key '{raw}'. Run `aitoolbox cli list` to see the supported keys."
        )))
    }
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// `--json` passes the server's plugin records through untouched; the human
/// form wraps them so `print_human` can list the new order with ranks.
fn reorder_output(json_mode: bool, response: Value) -> Value {
    if json_mode {
        return response;
    }
    match response.as_array() {
        Some(items) => json!({ "order": items }),
        None => response,
    }
}

fn reorder_line(index: usize, item: &Value) -> String {
    format!("#{} {}", index + 1, summarize_item(item))
}

fn print_value(json_mode: bool, value: &Value) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string())
        );
        return;
    }
    print_human(value);
}

/// `providers=alpha@08:00,beta` for one plan; `(none)` when empty. Providers
/// with notifications enabled append `[notify=<mode>: <channels|all>]`.
fn checkin_provider_list(plan: &Map<String, Value>) -> String {
    let providers = plan
        .get("providers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if providers.is_empty() {
        return "(none)".to_string();
    }
    providers
        .iter()
        .filter_map(Value::as_object)
        .map(|provider| {
            let id = text(provider.get("providerId"));
            let mut entry = match provider
                .get("customStartTime")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(custom) => format!("{id}@{custom}"),
                None => id,
            };
            let notify_mode = provider
                .get("notifyMode")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && *value != "off");
            if let Some(notify_mode) = notify_mode {
                let channels = provider
                    .get("notifyChannelIds")
                    .and_then(Value::as_array)
                    .map(|ids| {
                        ids.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .filter(|channels| !channels.is_empty())
                    .unwrap_or_else(|| "all".to_string());
                entry.push_str(&format!("[notify={notify_mode}: {channels}]"));
            }
            entry
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One line per check-in plan: `<name>  <id>  [enabled|disabled]  HH:mm-HH:mm  providers=...`.
fn summarize_checkin_plan(plan: &Map<String, Value>) -> String {
    let id = text(plan.get("id"));
    let name = plan
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut line = if name.is_empty() || name == id {
        id
    } else {
        format!("{name}  {id}")
    };
    line.push_str(match plan.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line.push_str(&format!(
        "  {}-{}",
        text(plan.get("startTime")),
        text(plan.get("endTime"))
    ));
    line.push_str(&format!("  providers={}", checkin_provider_list(plan)));
    if let Some(last_run_at) = plan
        .get("lastRunAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        line.push_str(&format!("  last_run={last_run_at}"));
    }
    line
}

/// `<timestamp>  <provider> / <account>  <source>  <outcome>  [plan=<name>]  [message]`.
fn summarize_checkin_run(record: &Map<String, Value>) -> String {
    let non_empty = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let provider = non_empty("providerName")
        .or_else(|| non_empty("providerId"))
        .unwrap_or_else(|| "-".to_string());
    let account = non_empty("accountDisplayName")
        .or_else(|| non_empty("accountKey"))
        .unwrap_or_else(|| "-".to_string());
    let source = non_empty("source").unwrap_or_else(|| "-".to_string());
    let outcome = non_empty("outcome").unwrap_or_else(|| "-".to_string());
    let mut line = format!(
        "{}  {provider} / {account}  {source}  {outcome}",
        text(record.get("timestamp"))
    );
    if let Some(plan_name) = non_empty("planName") {
        line.push_str(&format!("  plan={plan_name}"));
    }
    if let Some(message) = non_empty("message") {
        line.push_str(&format!("  {message}"));
    }
    line
}

fn format_checkin_retry_lines(object: &Map<String, Value>) -> Vec<String> {
    let auto_enabled = object
        .get("autoRetryEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delay = object
        .get("retryDelayMinutes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_retries = object
        .get("maxRetriesPerDay")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let fixed_enabled = object
        .get("fixedRetryEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fixed_times = object
        .get("fixedRetryTimes")
        .and_then(Value::as_array)
        .map(|times| {
            times
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let auto_detail = if auto_enabled {
        format!("yes (every {delay}m, max {max_retries}/day)")
    } else {
        "no".to_string()
    };
    let fixed_detail = if fixed_enabled {
        if fixed_times.is_empty() {
            "yes (no times)".to_string()
        } else {
            format!("yes ({fixed_times})")
        }
    } else {
        "no".to_string()
    };
    vec![
        format!("auto retry:     {auto_detail}"),
        format!("fixed retry:    {fixed_detail}"),
    ]
}

/// Snapshot for `plugin checkin status`: today's progress, next run, plans
/// (with nested overview rows) and the retry rules.
fn format_checkin_snapshot(object: &Map<String, Value>) -> Vec<String> {
    let config = object.get("config").and_then(Value::as_object);
    let schedule = match config
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool)
    {
        Some(true) => "enabled",
        Some(false) => "disabled",
        None => "-",
    };
    let number = |key: &str| object.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut lines = vec![
        format!("beijing day:    {}", text(object.get("beijingDay"))),
        format!("schedule:       {schedule}"),
        format!("next run:       {}", text(object.get("nextRunAt"))),
        format!(
            "today:          {}/{} completed, {} failed",
            number("todayCompletedAccounts"),
            number("todayTotalAccounts"),
            number("todayFailedAccounts"),
        ),
    ];
    let plans = object
        .get("plans")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if plans.is_empty() {
        lines.push("plans:          (none)".to_string());
    } else {
        lines.push(format!("plans:          {}", plans.len()));
        for overview in plans {
            let Some(overview) = overview.as_object() else {
                continue;
            };
            let Some(plan) = overview.get("plan").and_then(Value::as_object) else {
                continue;
            };
            let completed = overview
                .get("completedAccounts")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total = overview
                .get("totalAccounts")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let failed = overview
                .get("failedAccounts")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            lines.push(format!(
                "  {}  {completed}/{total} completed, {failed} failed",
                summarize_checkin_plan(plan)
            ));
        }
    }
    if let Some(retry) = config
        .and_then(|config| config.get("retry"))
        .and_then(Value::as_object)
    {
        lines.extend(format_checkin_retry_lines(retry));
    }
    lines
}

/// Schedule config for `plugin checkin set-enabled`.
fn format_checkin_config(object: &Map<String, Value>) -> Vec<String> {
    let schedule = if object.get("enabled").and_then(Value::as_bool) == Some(true) {
        "enabled"
    } else {
        "disabled"
    };
    let mut lines = vec![format!("schedule:       {schedule}")];
    if let Some(updated_at) = object
        .get("updatedAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("updated:        {updated_at}"));
    }
    let plans = object
        .get("plans")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if plans.is_empty() {
        lines.push("plans:          (none)".to_string());
    } else {
        lines.push(format!("plans:          {}", plans.len()));
        for plan in plans {
            if let Some(plan) = plan.as_object() {
                lines.push(format!("  {}", summarize_checkin_plan(plan)));
            }
        }
    }
    if let Some(retry) = object.get("retry").and_then(Value::as_object) {
        lines.extend(format_checkin_retry_lines(retry));
    }
    lines
}

/// One saved plan (`plan-upsert`, `plan-enable`, `plan-disable`).
fn format_checkin_plan(object: &Map<String, Value>) -> Vec<String> {
    let id = text(object.get("id"));
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let title = if name.is_empty() || name == id {
        id
    } else {
        format!("{name}  {id}")
    };
    let status = match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "disabled",
        _ => "enabled",
    };
    let mut lines = vec![
        format!("plan:           {title}"),
        format!("status:         {status}"),
        format!(
            "window:         {}-{}",
            text(object.get("startTime")),
            text(object.get("endTime"))
        ),
        format!("providers:      {}", checkin_provider_list(object)),
    ];
    if let Some(last_run_at) = object
        .get("lastRunAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("last run:       {last_run_at}"));
    }
    lines
}

/// Result of `plan-run`: totals plus one line per account outcome.
fn format_checkin_plan_run(object: &Map<String, Value>) -> Vec<String> {
    let number = |key: &str| object.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut lines = vec![
        format!("plan:           {}", text(object.get("planId"))),
        format!(
            "total:          {} (succeeded {}, failed {}, skipped {})",
            number("total"),
            number("succeeded"),
            number("failed"),
            number("skipped"),
        ),
    ];
    let results = object
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if results.is_empty() {
        lines.push("(no results)".to_string());
    } else {
        for result in results {
            if let Some(result) = result.as_object() {
                lines.push(summarize_checkin_run(result));
            }
        }
    }
    lines
}

/// Filtered run history for `plugin checkin runs`.
fn format_checkin_runs(object: &Map<String, Value>) -> Vec<String> {
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let total = object.get("total").and_then(Value::as_u64).unwrap_or(0);
    let mut lines = vec![format!(
        "total:          {total} (showing {})",
        items.len()
    )];
    if items.is_empty() {
        lines.push("(none)".to_string());
        return lines;
    }
    for item in items {
        if let Some(item) = item.as_object() {
            lines.push(summarize_checkin_run(item));
        }
    }
    lines
}

fn print_human(value: &Value) {
    if value.is_null() {
        println!("ok");
        return;
    }
    if let Some(items) = value.as_array() {
        if items.is_empty() {
            println!("(none)");
            return;
        }
        for item in items {
            println!("{}", summarize_item(item));
        }
        return;
    }
    if let Some(object) = value.as_object() {
        // Script export prints the .task.js content verbatim so it can be
        // redirected straight to a file.
        if let Some(content) = task_export_content(object) {
            print!("{content}");
            return;
        }
        // Scheduled tasks, task scripts and notification settings.
        if let Some(lines) = format_plugin_tasks_human(object) {
            for line in lines {
                println!("{line}");
            }
            return;
        }
        // Reader probes come first: a probe result also carries `ok`, and the
        // generic "ok" arm below would hide its stage and error details.
        if object.contains_key("stage") && object.contains_key("discoveredCount") {
            for line in format_reader_probe(object) {
                println!("{line}");
            }
            return;
        }
        // Runtime-path probes carry `ok` plus the resolved executable fields.
        // Check them before the generic shapes so a failure still shows its
        // error instead of collapsing into the generic `ok` arm.
        if object.contains_key("ok") && object.contains_key("resolvedPath") {
            for line in format_reader_runtime_probe(object) {
                println!("{line}");
            }
            return;
        }
        // Gateway API keys: creation / rotation carry the masked view plus a
        // marker so the human form can point at the desktop workspace.
        if object.get("secretHint").and_then(Value::as_bool) == Some(true) {
            if let Some(view) = object.get("apiKey").and_then(Value::as_object) {
                for line in format_api_key_detail(view) {
                    println!("{line}");
                }
            }
            println!(
                "note:           the full secret is only shown in the desktop app (Plugins -> API Keys)"
            );
            return;
        }
        if object.contains_key("authEnabled") && object.contains_key("items") {
            for line in format_api_key_list(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("apiKeyId") && object.contains_key("summary") {
            for line in format_api_key_usage(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("apiKeyId") && object.contains_key("configured") {
            for line in format_api_key_limit_status(object) {
                println!("{line}");
            }
            return;
        }
        if let Some(lines) = format_api_key_reset_lines(object) {
            for line in lines {
                println!("{line}");
            }
            return;
        }
        // Gateway IP bans: list (`{ policy, items }`), policy save, manual ban
        // entry and delete (`{ removed, ip }` / `{ removed, all }`).
        if let Some(lines) = format_ip_ban_removal(object) {
            for line in lines {
                println!("{line}");
            }
            return;
        }
        if object.get("policy").is_some_and(Value::is_object)
            && object.get("items").is_some_and(Value::is_array)
        {
            for line in format_ip_ban_list(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("ip")
            && object.contains_key("permanent")
            && object.contains_key("bannedAt")
        {
            for line in format_ip_ban_entry(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("threshold")
            && object.contains_key("windowSecs")
            && object.contains_key("banMinutes")
            && object.contains_key("exemptLoopback")
        {
            for line in format_ip_ban_policy(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("keyPreview") && object.contains_key("keyPrefix") {
            for line in format_api_key_detail(object) {
                println!("{line}");
            }
            return;
        }
        // Plugin search aggregation, provider/account strategy and proxy,
        // account enable/reorder and list-sort responses.
        if let Some(lines) = format_plugin_ops_human(object) {
            for line in lines {
                println!("{line}");
            }
            return;
        }
        // Check-in orchestration responses. The plan and snapshot shapes are
        // checked before the generic collection loop so nested arrays do not
        // collapse into `(none)`.
        if object.contains_key("beijingDay")
            && object.contains_key("todayTotalAccounts")
            && object.contains_key("config")
            && object.contains_key("plans")
        {
            for line in format_checkin_snapshot(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("enabled")
            && object.contains_key("randomSeed")
            && object.contains_key("plans")
            && object.contains_key("retry")
        {
            for line in format_checkin_config(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("autoRetryEnabled")
            && object.contains_key("retryDelayMinutes")
            && object.contains_key("maxRetriesPerDay")
            && object.contains_key("fixedRetryEnabled")
            && object.contains_key("fixedRetryTimes")
        {
            for line in format_checkin_retry_lines(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("id")
            && object.contains_key("startTime")
            && object.contains_key("endTime")
            && object.contains_key("providers")
            && object.contains_key("enabled")
        {
            for line in format_checkin_plan(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("planId")
            && object.contains_key("total")
            && object.contains_key("succeeded")
            && object.contains_key("failed")
            && object.contains_key("skipped")
            && object.contains_key("results")
        {
            for line in format_checkin_plan_run(object) {
                println!("{line}");
            }
            return;
        }
        if object.len() == 2
            && object.get("items").is_some_and(Value::is_array)
            && object.get("total").is_some_and(Value::is_number)
        {
            for line in format_checkin_runs(object) {
                println!("{line}");
            }
            return;
        }
        if object.get("deleted").and_then(Value::as_bool) == Some(true) {
            if let Some(plan_id) = object.get("planId").and_then(Value::as_str) {
                println!("deleted plan:   {plan_id}");
                return;
            }
            if let Some(id) = object.get("id").and_then(Value::as_str) {
                println!("deleted:        {id}");
                return;
            }
        }
        if object.len() == 1 {
            if let Some(removed) = object.get("removed").and_then(Value::as_bool) {
                println!("removed:        {}", if removed { "yes" } else { "no" });
                return;
            }
            if let Some(removed) = object.get("removed").and_then(Value::as_u64) {
                println!("removed:        {removed} records");
                return;
            }
        }
        if object.contains_key("cleared")
            && object.contains_key("modelId")
            && object.len() == 2
        {
            let model = object
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("all");
            println!(
                "cleared:        {}  model={model}",
                object.get("cleared").and_then(Value::as_u64).unwrap_or(0)
            );
            return;
        }
        if object.contains_key("stickyMode")
            && object.contains_key("stickyTtlSecs")
            && object.contains_key("sessions")
            && object.contains_key("totalCount")
        {
            for line in format_sticky_snapshot(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("sessionKey")
            && object.contains_key("targetId")
            && object.contains_key("rebindCandidates")
        {
            for line in format_sticky_session_view(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("running") && object.contains_key("discoveryFile") {
            println!("enabled:        {}", bool_text(object.get("enabled")));
            println!("running:        {}", bool_text(object.get("running")));
            println!("url:            {}", text(object.get("url")));
            println!("approval mode:  {}", text(object.get("approvalMode")));
            println!("discovery file: {}", text(object.get("discoveryFile")));
            return;
        }
        if object.contains_key("bunManualPath") && object.contains_key("npmRegistry") {
            for line in format_plugin_settings(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("totalInspected") && object.contains_key("items") {
            for line in format_dedupe_report(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("loadBalancerStrategy")
            && object.contains_key("stickyTtlSecs")
        {
            println!(
                "strategy:       {}",
                text(object.get("loadBalancerStrategy"))
            );
            println!("sticky mode:    {}", text(object.get("stickyMode")));
            println!(
                "sticky ttl:     {}s",
                object
                    .get("stickyTtlSecs")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            );
            println!("endpoint:       {}", text(object.get("endpointUrl")));
            println!(
                "gateway:        {}",
                bool_text(object.get("gatewayRunning"))
            );
            return;
        }
        if object.contains_key("created")
            && object.contains_key("skipped")
            && object.contains_key("routes")
        {
            println!(
                "created:        {}",
                object
                    .get("created")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            );
            println!(
                "updated:        {}",
                object
                    .get("updated")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            );
            println!(
                "skipped:        {}",
                object
                    .get("skipped")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            );
            for route in object
                .get("routes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                println!("{}", summarize_item(route));
            }
            return;
        }
        if object.contains_key("endpointUrl") && object.contains_key("tools") {
            println!("endpoint:       {}", text(object.get("endpointUrl")));
            println!("alias:          {}", text(object.get("aliasUrl")));
            println!(
                "gateway:        {}",
                bool_text(object.get("gatewayRunning"))
            );
            println!("mcp server:     {}", text(object.get("mcpServerId")));
            let tools = object
                .get("tools")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if tools.is_empty() {
                println!("(no plugin tools)");
            }
            for tool in tools {
                println!("{}", summarize_tool(tool));
            }
            return;
        }
        if let Some(server_id) = object.get("mcpServerId").and_then(Value::as_str) {
            println!("mcp server:     {server_id}");
            return;
        }
        if let Some(items) = object.get("order").and_then(Value::as_array) {
            if items.is_empty() {
                println!("(none)");
                return;
            }
            for (index, item) in items.iter().enumerate() {
                println!("{}", reorder_line(index, item));
            }
            return;
        }
        // Single custom channel / model route / test result objects carry
        // nested arrays (`models`, `targets`) and must be matched BEFORE the
        // generic collection loop below; otherwise `channel get/create/update`
        // would print `(none)` or a bare model list instead of the channel.
        if object.contains_key("referencedRouteCount") && object.contains_key("name") {
            for line in format_channel_detail(object) {
                println!("{line}");
            }
            return;
        }
        if let Some(line) = format_routing_object_human(value, object) {
            println!("{line}");
            return;
        }
        if object.contains_key("matched") && object.contains_key("reason") {
            for line in format_usage_detect(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("channelId") && object.contains_key("entries") {
            for line in format_channel_quota_record(object) {
                println!("{line}");
            }
            return;
        }
        if object.get("deleted").and_then(Value::as_bool) == Some(true) {
            if let Some(model_id) = object.get("model_id").and_then(Value::as_str) {
                println!("deleted:        {model_id}");
                return;
            }
        }
        if object.contains_key("inserted_count") && object.contains_key("attempts") {
            for line in format_pricing_sync(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("matchedModelId") && object.contains_key("matchKind") {
            println!("{}", summarize_pricing_resolve(object));
            return;
        }
        if object.contains_key("model_id") && object.contains_key("input_cost_per_million") {
            println!("{}", summarize_model_pricing(object));
            return;
        }
        if object.contains_key("providerCount") && object.contains_key("modelCount") {
            for line in format_catalog_status(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("skill_id")
            && object.contains_key("content_changed")
            && object.contains_key("targets")
        {
            for line in format_skill_update_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("server")
            && object.contains_key("previousTools")
            && object.contains_key("syncResults")
        {
            for line in format_mcp_enable_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("total_tools_scanned")
            && object.contains_key("total_servers_found")
            && object.contains_key("servers")
        {
            for line in format_mcp_scan_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("servers_imported")
            && object.contains_key("servers_skipped")
            && object.contains_key("servers_duplicated")
        {
            for line in format_mcp_import_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("tool")
            && object.get("results").is_some_and(Value::is_array)
        {
            for line in format_mcp_sync_response(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("server_type")
            && object.contains_key("server_config")
            && object.contains_key("enabled_tools")
        {
            for line in format_mcp_server_detail(object) {
                println!("{line}");
            }
            return;
        }
        // Frontend window.localStorage operations (`ui-storage`): list
        // (`{ count, items }`), get (`{ key, exists, value, sizeBytes }`), set
        // (`{ key, sizeBytes, previousExists }`), delete (`{ key, removed }`)
        // and clear (`{ removedCount, removedKeys }`).
        if object.contains_key("count") && object.get("items").is_some_and(Value::is_array) {
            for line in format_ui_storage_list(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("key")
            && object.contains_key("exists")
            && object.contains_key("sizeBytes")
        {
            for line in format_ui_storage_item(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("key") && object.contains_key("previousExists") {
            for line in format_ui_storage_set_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("key") && object.get("removed").is_some_and(Value::is_boolean) {
            for line in format_ui_storage_delete_result(object) {
                println!("{line}");
            }
            return;
        }
        if object.contains_key("removedCount") {
            for line in format_ui_storage_clear_result(object) {
                println!("{line}");
            }
            return;
        }
        for key in ["clis", "providers", "plugins", "prompts", "models", "items"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                if items.is_empty() {
                    println!("(none)");
                    return;
                }
                for item in items {
                    println!("{}", summarize_item(item));
                }
                return;
            }
        }
        if let Some(logs) = object.get("logs").and_then(Value::as_array) {
            for log in logs {
                println!("{}", serde_json::to_string(log).unwrap_or_default());
            }
            return;
        }
        if object.contains_key("ok") {
            println!("ok");
            return;
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Dispatches human output for plugin search aggregation and the provider /
/// account / sort control routes. Returns `None` for other shapes so
/// `print_human` can keep its existing fallbacks.
fn format_plugin_ops_human(object: &Map<String, Value>) -> Option<Vec<String>> {
    if let Some(lines) = format_rate_limit_human(object) {
        return Some(lines);
    }
    if object.len() == 1
        && object
            .get("listings")
            .is_some_and(Value::is_array)
    {
        let listings = object
            .get("listings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        return Some(format_market_listings(listings));
    }
    if object.contains_key("sources")
        && object.contains_key("cacheEntries")
        && object.contains_key("endpointUrl")
    {
        return Some(format_search_listing(object));
    }
    if object.contains_key("defaultMode")
        && object.contains_key("defaultLimit")
        && object.contains_key("fastLimit")
    {
        return Some(format_search_config(object));
    }
    if object.contains_key("sourceKey")
        && object.contains_key("modes")
        && !object.contains_key("pluginId")
    {
        return Some(vec![summarize_search_source_config(object)]);
    }
    if object.contains_key("mode") && object.get("queries").is_some_and(Value::is_array) {
        return Some(format_search_query(object));
    }
    if object.get("pages").is_some_and(Value::is_array) && object.contains_key("omittedPages") {
        return Some(format_search_fetch(object));
    }
    if object.len() == 1 && object.get("cleared").is_some_and(Value::is_number) {
        return Some(vec![format!(
            "cleared:        {} cache entries",
            object.get("cleared").and_then(Value::as_u64).unwrap_or(0)
        )]);
    }
    if object.contains_key("provider")
        && object.contains_key("account")
        && object.contains_key("proxy")
    {
        return Some(format_proxy_result(object, true));
    }
    if object.contains_key("provider") && object.contains_key("proxy") {
        return Some(format_proxy_result(object, false));
    }
    if object.contains_key("provider")
        && object.get("headerOverrides").is_some_and(Value::is_array)
        && object.get("bodyOverrides").is_some_and(Value::is_array)
    {
        return Some(format_provider_overrides_result(object));
    }
    if object.contains_key("provider")
        && object.get("transformOptions").is_some_and(Value::is_object)
    {
        return Some(format_provider_transform_options_result(object));
    }
    if object.len() == 2
        && object.contains_key("provider")
        && object.contains_key("strategy")
    {
        return Some(vec![
            format!("provider:       {}", text(object.get("provider"))),
            format!("strategy:       {}", text(object.get("strategy"))),
        ]);
    }
    if object.contains_key("id")
        && object.contains_key("pluginId")
        && object.contains_key("providerId")
        && object.contains_key("enabled")
        && object.contains_key("sortIndex")
    {
        return Some(format_plugin_account_meta(object));
    }
    if object.contains_key("sortMode") && object.get("order").is_some_and(Value::is_array) {
        return Some(format_plugin_sort_state(object));
    }
    if object.get("pluginId").is_some_and(Value::is_string)
        && object.get("pageCsp").is_some_and(Value::is_object)
    {
        return Some(format_plugin_page_policy(object));
    }
    None
}

/// Human output for `plugin rate-limit get|list|set|reset` responses,
/// including the channel default config, per-model rule summaries and live
/// per-model statuses.
fn format_rate_limit_human(object: &Map<String, Value>) -> Option<Vec<String>> {
    if object.len() == 1 && object.get("statuses").is_some_and(Value::is_object) {
        let statuses = object
            .get("statuses")
            .and_then(Value::as_object)
            .expect("checked above");
        if statuses.is_empty() {
            return Some(vec!["(no channel rate limits configured)".to_string()]);
        }
        let mut lines = Vec::new();
        for (channel_id, status) in statuses {
            if let Some(status) = status.as_object() {
                lines.extend(format_rate_limit_status_lines(channel_id, status));
            }
        }
        return Some(lines);
    }
    if object.contains_key("channelId")
        && object.contains_key("exhausted")
        && object.contains_key("subjects")
    {
        let channel_id = text(object.get("channelId"));
        return Some(format_rate_limit_status_lines(&channel_id, object));
    }
    if object.contains_key("channelId") && object.contains_key("rateLimit") {
        let mut lines = vec![format!("channel:        {}", text(object.get("channelId")))];
        match object.get("rateLimit").and_then(Value::as_object) {
            Some(config) => lines.extend(format_rate_limit_config_lines("rate limit", config)),
            None => lines.push("rate limit:     (cleared)".to_string()),
        }
        return Some(lines);
    }
    if object.get("reset").and_then(Value::as_bool) == Some(true)
        && object.contains_key("channelId")
    {
        return Some(vec![
            format!("channel:        {}", text(object.get("channelId"))),
            "reset:          yes".to_string(),
        ]);
    }
    None
}

fn format_rate_limit_config_lines(prefix: &str, config: &Map<String, Value>) -> Vec<String> {
    let scope = text(config.get("scope"));
    let window_mode = text(config.get("windowMode"));
    let label = if prefix == "config" {
        format!("{prefix}:         ")
    } else {
        format!("{prefix}: ")
    };
    let mut lines = vec![format!(
        "{label}{} (scope={scope}, window={window_mode})",
        format_rate_limit_config_dimensions(config)
    )];
    if let Some(rules) = config.get("modelRules").and_then(Value::as_array) {
        for rule in rules.iter().filter_map(Value::as_object) {
            let model_ids = rule
                .get("modelIds")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let rule_scope = text(rule.get("scope"));
            let rule_window = text(rule.get("windowMode"));
            lines.push(format!(
                "  model {model_ids}: {} (scope={rule_scope}, window={rule_window})",
                format_rate_limit_config_dimensions(rule)
            ));
        }
    }
    lines
}

fn format_rate_limit_config_dimensions(config: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    for key in ["rpm", "rph", "rpd", "tpm"] {
        if let Some(value) = config.get(key).and_then(Value::as_u64) {
            parts.push(format!("{key}={value}"));
        }
    }
    if let Some(value) = config.get("maxConcurrent").and_then(Value::as_u64) {
        let mut concurrency = format!("maxConcurrent={value}");
        if let Some(queue) = config.get("queueSize").and_then(Value::as_u64) {
            concurrency.push_str(&format!(" queueSize={queue}"));
        }
        if let Some(timeout) = config.get("queueTimeoutMs").and_then(Value::as_u64) {
            concurrency.push_str(&format!(" queueTimeoutMs={timeout}"));
        }
        parts.push(concurrency);
    }
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(" ")
    }
}

fn format_rate_limit_status_lines(
    channel_id: &str,
    status: &Map<String, Value>,
) -> Vec<String> {
    let state = if status.get("exhausted").and_then(Value::as_bool) == Some(true) {
        "exhausted"
    } else {
        "available"
    };
    let mut lines = vec![format!("channel:        {channel_id}  [{state}]")];
    match status.get("config").and_then(Value::as_object) {
        Some(config) => lines.extend(format_rate_limit_config_lines("config", config)),
        None => lines.push("config:         (none)".to_string()),
    }
    if let Some(overall) = status.get("overall").and_then(Value::as_object) {
        lines.push(format!(
            "overall:        {}",
            format_rate_limit_subject_status(overall)
        ));
    }
    for subject in status
        .get("subjects")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(subject) = subject.as_object() {
            lines.push(format!(
                "  subject:      {}",
                format_rate_limit_subject_status(subject)
            ));
        }
    }
    for model in status
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(model) = model.as_object() else {
            continue;
        };
        let model_id = text(model.get("modelId"));
        let scope = text(model.get("scope"));
        let window = text(model.get("windowMode"));
        let model_state = if model.get("exhausted").and_then(Value::as_bool) == Some(true) {
            "exhausted"
        } else {
            "available"
        };
        lines.push(format!(
            "  model {model_id}: {model_state} (scope={scope}, window={window})"
        ));
        if let Some(overall) = model.get("overall").and_then(Value::as_object) {
            lines.push(format!(
                "    overall:    {}",
                format_rate_limit_subject_status(overall)
            ));
        }
        for subject in model
            .get("subjects")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if let Some(subject) = subject.as_object() {
                lines.push(format!(
                    "    subject:    {}",
                    format_rate_limit_subject_status(subject)
                ));
            }
        }
    }
    lines
}

fn format_rate_limit_subject_status(subject: &Map<String, Value>) -> String {
    let subject_key = text(subject.get("subjectKey"));
    let label = subject
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut summary = format_rate_limit_subject_dimensions(subject);
    if subject.get("exhausted").and_then(Value::as_bool) == Some(true) {
        summary.push_str(" [exhausted]");
    }
    let mut prefix = if subject_key.is_empty() {
        "channel".to_string()
    } else {
        subject_key
    };
    if !label.is_empty() {
        prefix.push_str(&format!(" ({label})"));
    }
    format!("{prefix}: {summary}")
}

fn format_rate_limit_subject_dimensions(subject: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    for key in ["rpm", "rph", "rpd", "tpm"] {
        if let Some(status) = subject.get(key).and_then(Value::as_object) {
            let current = status.get("current").and_then(Value::as_u64).unwrap_or(0);
            let limit = status.get("limit").and_then(Value::as_u64).unwrap_or(0);
            parts.push(format!("{key}={current}/{limit}"));
        }
    }
    if let Some(concurrency) = subject.get("concurrency").and_then(Value::as_object) {
        let in_flight = concurrency
            .get("inFlight")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_concurrent = concurrency
            .get("maxConcurrent")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let waiting = concurrency
            .get("waiting")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        parts.push(format!(
            "concurrency={in_flight}/{max_concurrent} waiting={waiting}"
        ));
    }
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(" ")
    }
}

fn format_market_listings(listings: &[Value]) -> Vec<String> {
    if listings.is_empty() {
        return vec!["(no market listings)".to_string()];
    }
    listings
        .iter()
        .filter_map(Value::as_object)
        .map(summarize_market_listing)
        .collect()
}

/// `<package|installSpec>  <kind>  <name>  [installed|available]  latest=<version>  <summary>`
fn summarize_market_listing(listing: &Map<String, Value>) -> String {
    let package = listing
        .get("package")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            listing
                .get("installSpec")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("-");
    let kind = listing
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    let name = listing
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    let latest_version = listing
        .get("latestVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    let installed = if listing.get("installed").and_then(Value::as_bool) == Some(true) {
        "[installed]"
    } else {
        "[available]"
    };
    let mut line = format!("{package}  {kind}  {name}  {installed}  latest={latest_version}");
    if let Some(summary) = market_listing_summary(listing) {
        line.push_str(&format!("  {summary}"));
    }
    line
}

fn market_listing_summary(listing: &Map<String, Value>) -> Option<String> {
    let summary = listing.get("summary").and_then(Value::as_object);
    for key in ["zh", "en"] {
        if let Some(text) = summary
            .and_then(|summary| summary.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(text.to_string());
        }
    }
    listing
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn format_search_listing(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("endpoint:       {}", text(object.get("endpointUrl"))),
        format!("gateway:        {}", bool_text(object.get("gatewayRunning"))),
        format!("mcp server:     {}", text(object.get("mcpServerId"))),
        format!("mcp synced:     {}", bool_text(object.get("mcpSynced"))),
        format!("cache entries:  {}", text(object.get("cacheEntries"))),
    ];
    let sources = object
        .get("sources")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if sources.is_empty() {
        lines.push("(no search sources)".to_string());
        return lines;
    }
    lines.push(format!("sources:        {}", sources.len()));
    for source in sources {
        if let Some(source) = source.as_object() {
            lines.push(format!("  {}", summarize_search_source_view(source)));
        }
    }
    lines
}

fn summarize_search_source_view(object: &Map<String, Value>) -> String {
    let source_key = text(object.get("sourceKey"));
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let plugin = object
        .get("pluginName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            object
                .get("pluginId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        });
    let mut line = source_key;
    if let Some(name) = name {
        line.push_str(&format!("  {name}"));
    }
    if let Some(plugin) = plugin {
        line.push_str(&format!("  plugin={plugin}"));
    }
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    if object.get("fallbackOnly").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [fallback-only]");
    }
    if object.get("readPriority").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [read-priority]");
    }
    line.push_str(&format!(
        "  modes={}",
        joined_or_dash(&string_list(object.get("modes")))
    ));
    line.push_str(&format!(
        "  order={}  timeout={}s",
        text(object.get("order")),
        text(object.get("timeoutSecs"))
    ));
    line.push_str(&format!(
        "  reads={} searches={}",
        bool_text(object.get("reads")),
        bool_text(object.get("searches"))
    ));
    line
}

fn summarize_search_source_config(object: &Map<String, Value>) -> String {
    let mut line = text(object.get("sourceKey"));
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    if object.get("fallbackOnly").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [fallback-only]");
    }
    line.push_str(&format!(
        "  modes={}",
        joined_or_dash(&string_list(object.get("modes")))
    ));
    line.push_str(&format!(
        "  order={}  timeout={}s",
        text(object.get("order")),
        text(object.get("timeoutSecs"))
    ));
    line
}

fn format_search_config(object: &Map<String, Value>) -> Vec<String> {
    let fetch_order = string_list(object.get("fetchOrder"));
    let mut lines = vec![
        format!("mode:           {}", text(object.get("defaultMode"))),
        format!("default limit:  {}", text(object.get("defaultLimit"))),
        format!("fast limit:     {}", text(object.get("fastLimit"))),
        format!("fast timeout:   {}s", text(object.get("fastTimeoutSecs"))),
        format!(
            "cache:          {} (ttl={}s, max={})",
            bool_text(object.get("cacheEnabled")),
            text(object.get("cacheTtlSecs")),
            text(object.get("cacheMaxEntries"))
        ),
        format!(
            "mcp response:   {} chars",
            text(object.get("mcpMaxResponseChars"))
        ),
        format!(
            "mcp content:    {} chars",
            text(object.get("mcpMaxContentChars"))
        ),
        format!(
            "mcp fetch:      {} chars",
            text(object.get("mcpMaxFetchContentChars"))
        ),
        format!(
            "mcp queries:    max={} default-limit={}",
            text(object.get("mcpMaxQueries")),
            text(object.get("mcpDefaultLimit"))
        ),
        format!(
            "fetch order:    {}",
            if fetch_order.is_empty() {
                "(auto)".to_string()
            } else {
                fetch_order.join(", ")
            }
        ),
    ];
    let sources = object
        .get("sources")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.push(format!("sources:        {}", sources.len()));
    for source in sources {
        if let Some(source) = source.as_object() {
            lines.push(format!("  {}", summarize_search_source_config(source)));
        }
    }
    lines
}

fn joined_or_dash(items: &[&str]) -> String {
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(",")
    }
}

fn compress_search_snippet(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut truncated: String = collapsed.chars().take(max_chars).collect();
    truncated.push_str("...");
    truncated
}

fn search_channels_text(query: &Map<String, Value>) -> String {
    let mut entries: Vec<(String, String)> = query
        .get("channelElapsedMs")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(channel, elapsed)| {
                    elapsed
                        .as_u64()
                        .map(|ms| (channel.clone(), format!("{channel}={ms}ms")))
                })
                .collect()
        })
        .unwrap_or_default();
    if !entries.is_empty() {
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        return entries
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(", ");
    }
    let channels = string_list(query.get("channels"));
    if channels.is_empty() {
        "-".to_string()
    } else {
        channels.join(", ")
    }
}

fn format_search_query(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("mode:           {}", text(object.get("mode"))),
        format!("elapsed:        {}ms", text(object.get("elapsedMs"))),
    ];
    let queries = object
        .get("queries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if queries.is_empty() {
        lines.push("(no queries)".to_string());
        return lines;
    }
    for query in queries {
        let Some(query) = query.as_object() else {
            continue;
        };
        let results = query
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut meta = format!(
            "  results={}  cached={}  elapsed={}ms  channels={}",
            results.len(),
            bool_text(query.get("cached")),
            text(query.get("elapsedMs")),
            search_channels_text(query)
        );
        if query.get("truncated").and_then(Value::as_bool) == Some(true) {
            meta.push_str("  [truncated]");
        }
        if let Some(omitted) = query
            .get("omittedResults")
            .and_then(Value::as_u64)
            .filter(|omitted| *omitted > 0)
        {
            meta.push_str(&format!("  omitted={omitted}"));
        }
        lines.push(format!("query:          {}", text(query.get("query"))));
        lines.push(meta);
        if results.is_empty() {
            lines.push("  (no results)".to_string());
        }
        for (index, result) in results.iter().enumerate() {
            let Some(result) = result.as_object() else {
                continue;
            };
            lines.push(format!("  #{} {}", index + 1, text(result.get("title"))));
            lines.push(format!("     {}", text(result.get("url"))));
            let mut detail = format!("     score={}", text(result.get("score")));
            let sources = string_list(result.get("sources"));
            if !sources.is_empty() {
                detail.push_str(&format!("  sources={}", sources.join(", ")));
            }
            if let Some(published) = result
                .get("publishedAt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|published| !published.is_empty())
            {
                detail.push_str(&format!("  published={published}"));
            }
            lines.push(detail);
            let content = result
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let snippet = compress_search_snippet(content, 160);
            if !snippet.is_empty() {
                lines.push(format!("     {snippet}"));
            }
        }
        for error in query
            .get("errors")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let Some(error) = error.as_object() else {
                continue;
            };
            lines.push(format!(
                "  error: {}: {}",
                text(error.get("channel")),
                text(error.get("error"))
            ));
        }
    }
    lines
}

fn format_search_fetch(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("elapsed:        {}ms", text(object.get("elapsedMs"))),
        format!("truncated:      {}", bool_text(object.get("truncated"))),
        format!("omitted pages:  {}", text(object.get("omittedPages"))),
    ];
    let pages = object
        .get("pages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if pages.is_empty() {
        lines.push("(no pages)".to_string());
        return lines;
    }
    for page in pages {
        let Some(page) = page.as_object() else {
            continue;
        };
        let mut header = format!(
            "{}  channel={}  elapsed={}ms",
            text(page.get("url")),
            text(page.get("channel")),
            text(page.get("elapsedMs"))
        );
        if let Some(title) = page
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            header.push_str(&format!("  {title}"));
        }
        if page.get("truncated").and_then(Value::as_bool) == Some(true) {
            header.push_str("  [truncated]");
        }
        if let Some(error) = page
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            header.push_str(&format!("  error={error}"));
            lines.push(header);
            continue;
        }
        lines.push(header);
        let content = page
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let snippet = compress_search_snippet(content, 200);
        if !snippet.is_empty() {
            lines.push(format!("  {snippet}"));
        }
    }
    lines
}

fn format_proxy_result(object: &Map<String, Value>, include_account: bool) -> Vec<String> {
    let mut lines = vec![format!("provider:       {}", text(object.get("provider")))];
    if include_account {
        lines.push(format!("account:        {}", text(object.get("account"))));
    }
    let proxy = match object.get("proxy") {
        Some(Value::Object(proxy)) => {
            let mode = text(proxy.get("mode"));
            match proxy
                .get("proxyId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|proxy_id| !proxy_id.is_empty())
            {
                Some(proxy_id) => format!("{mode}  proxyId={proxy_id}"),
                None => mode,
            }
        }
        _ => "none".to_string(),
    };
    lines.push(format!("proxy:          {proxy}"));
    lines
}

fn summarize_header_override_row(row: &Value) -> String {
    let Some(row) = row.as_object() else {
        return row.to_string();
    };
    let op = text(row.get("op"));
    match op.as_str() {
        "set" => format!("set {} = {}", text(row.get("name")), text(row.get("value"))),
        "delete" => format!("delete {}", text(row.get("name"))),
        "rename" | "copy" => format!(
            "{op} {} -> {}",
            text(row.get("from")),
            text(row.get("to"))
        ),
        _ => op,
    }
}

fn summarize_body_override_row(row: &Value) -> String {
    let Some(row) = row.as_object() else {
        return row.to_string();
    };
    let op = text(row.get("op"));
    let path = text(row.get("path"));
    match op.as_str() {
        "set" | "set_if_absent" | "array_append" | "array_prepend" | "array_insert" => {
            let value = row
                .get("value")
                .map(Value::to_string)
                .unwrap_or_else(|| "-".to_string());
            format!("{op} {path} = {value}")
        }
        "delete" => format!("delete {path}"),
        "rename" | "copy" => format!(
            "{op} {} -> {}",
            text(row.get("from")),
            text(row.get("to"))
        ),
        "array_remove" => {
            let matcher = row.get("match").and_then(Value::as_object);
            let match_path = matcher
                .map(|matcher| text(matcher.get("path")))
                .unwrap_or_else(|| "-".to_string());
            let match_eq = matcher
                .map(|matcher| text(matcher.get("eq")))
                .unwrap_or_else(|| "-".to_string());
            format!("array_remove {path} where {match_path} == {match_eq}")
        }
        _ => op,
    }
}

fn format_provider_overrides_result(object: &Map<String, Value>) -> Vec<String> {
    let header_rows = object
        .get("headerOverrides")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let body_rows = object
        .get("bodyOverrides")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut lines = vec![
        format!("provider:       {}", text(object.get("provider"))),
        format!("header overrides: {}", header_rows.len()),
    ];
    for (index, row) in header_rows.iter().enumerate() {
        lines.push(format!(
            "  [{}] {}",
            index + 1,
            summarize_header_override_row(row)
        ));
    }
    lines.push(format!("body overrides: {}", body_rows.len()));
    for (index, row) in body_rows.iter().enumerate() {
        lines.push(format!(
            "  [{}] {}",
            index + 1,
            summarize_body_override_row(row)
        ));
    }
    lines
}

fn format_provider_transform_options_result(object: &Map<String, Value>) -> Vec<String> {
    let options = object
        .get("transformOptions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut enabled = Vec::new();
    for key in [
        "forceArrayInstructions",
        "forceArrayInputs",
        "forceArrayStop",
        "replaceDeveloperRoleWithSystem",
    ] {
        if options.get(key).and_then(Value::as_bool) == Some(true) {
            enabled.push(key.to_string());
        }
    }
    let mappings = options
        .get("reasoningEffortMapping")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let row = row.as_object()?;
                    Some(format!(
                        "{} -> {}",
                        text(row.get("from")),
                        text(row.get("to"))
                    ))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    vec![
        format!("provider:       {}", text(object.get("provider"))),
        format!(
            "transform options: {}",
            if enabled.is_empty() {
                "(none)".to_string()
            } else {
                enabled.join(", ")
            }
        ),
        format!(
            "reasoning mapping: {}",
            if mappings.is_empty() {
                "(none)".to_string()
            } else {
                mappings.join(", ")
            }
        ),
    ]
}

fn format_plugin_account_meta(object: &Map<String, Value>) -> Vec<String> {
    let id = text(object.get("id"));
    let account = match object
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != id)
    {
        Some(name) => format!("{id}  {name}"),
        None => id,
    };
    let mut lines = vec![
        format!("account:        {account}"),
        format!("plugin:         {}", text(object.get("pluginId"))),
    ];
    if object
        .get("providerId")
        .and_then(Value::as_str)
        .is_some_and(|provider| !provider.trim().is_empty())
    {
        lines.push(format!("provider:       {}", text(object.get("providerId"))));
    }
    lines.push(format!("enabled:        {}", bool_text(object.get("enabled"))));
    lines
}

fn format_plugin_sort_state(object: &Map<String, Value>) -> Vec<String> {
    let order = string_list(object.get("order"));
    vec![
        format!("sort mode:      {}", text(object.get("sortMode"))),
        format!(
            "order:          {}",
            if order.is_empty() {
                "(none)".to_string()
            } else {
                order.join(", ")
            }
        ),
    ]
}

/// Human output for `plugin page-policy get|set` (`PluginPagePolicyView`).
fn format_plugin_page_policy(object: &Map<String, Value>) -> Vec<String> {
    let line = |label: &str, value: String| format!("{label:<24}{value}");
    let mut lines = vec![
        line("plugin:", text(object.get("pluginId"))),
        line(
            "external csp:",
            bool_text(object.get("allowExternalCsp")).to_string(),
        ),
        line(
            "same origin:",
            bool_text(object.get("allowSameOrigin")).to_string(),
        ),
        line(
            "effective same origin:",
            bool_text(object.get("effectiveAllowSameOrigin")).to_string(),
        ),
        line(
            "isolated origin:",
            bool_text(object.get("isolatedOrigin")).to_string(),
        ),
        line(
            "isolated reason:",
            non_blank_text(object.get("isolatedOriginReason")),
        ),
    ];
    let page_csp = object.get("pageCsp").and_then(Value::as_object);
    let directives = [
        ("script-src", "scriptSrc"),
        ("connect-src", "connectSrc"),
        ("img-src", "imgSrc"),
        ("frame-src", "frameSrc"),
    ]
    .into_iter()
    .filter_map(|(directive, key)| {
        let values = page_csp
            .and_then(|csp| csp.get(key))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if values.is_empty() {
            None
        } else {
            Some((directive, values))
        }
    })
    .collect::<Vec<_>>();
    if directives.is_empty() {
        lines.push(line("declared CSP:", "none".to_string()));
    } else {
        lines.push(line(
            "declared CSP:",
            bool_text(object.get("hasDeclaredPageCsp")).to_string(),
        ));
        for (directive, values) in directives {
            lines.push(format!("  {directive}: {}", values.join(", ")));
        }
    }
    lines
}

/// Human output for `plugin settings` (GET and PUT share the same shape).
///
/// `0` is the documented "unlimited" value for the file-size and job budgets,
/// so it must not print as `0 MiB` / `0s`; the idle timeout never accepts 0.
fn format_plugin_settings(object: &Map<String, Value>) -> Vec<String> {
    let path_or_auto = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("auto")
            .to_string()
    };
    let node_path = object
        .get("readerRuntimes")
        .and_then(Value::as_object)
        .and_then(|runtimes| runtimes.get("node"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "auto".to_string());
    let limit_text = |key: &str, unit: &str| match object.get(key).and_then(Value::as_u64) {
        Some(0) => "unlimited".to_string(),
        Some(value) => format!("{value} {unit}"),
        None => "-".to_string(),
    };
    let interval = object
        .get("autoUpdateIntervalHours")
        .and_then(Value::as_u64)
        .map(|hours| hours.to_string())
        .unwrap_or_else(|| "-".to_string());
    let host_idle_sleep = if object
        .get("hostIdleSleepEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "on"
    } else {
        "off"
    };
    let host_idle_minutes = object
        .get("hostIdleSleepMinutes")
        .and_then(Value::as_u64)
        .map(|minutes| minutes.to_string())
        .unwrap_or_else(|| "-".to_string());
    vec![
        format!("bun path:       {}", path_or_auto("bunManualPath")),
        format!("node path:      {node_path}"),
        format!("npm registry:   {}", text(object.get("npmRegistry"))),
        format!("app proxy:      {}", bool_text(object.get("followAppProxy"))),
        format!(
            "auto update:    {} (every {interval}h)",
            bool_text(object.get("autoUpdateEnabled"))
        ),
        format!(
            "last check:     {}",
            text(object.get("lastAutoUpdateCheckAt"))
        ),
        format!("reader file:    {}", limit_text("readerMaxFileSizeMb", "MiB")),
        format!(
            "reader job:     {}",
            limit_text("readerJobTimeoutSecs", "s")
        ),
        format!(
            "reader idle:    {}",
            limit_text("readerIdleTimeoutSecs", "s")
        ),
        format!("host idle:      {host_idle_sleep} ({host_idle_minutes} min)"),
    ]
}

/// `auth enabled: yes`, the network card, plus one line per key for
/// `plugin api-keys list`, `auth` and `network`.
fn format_api_key_list(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![format!(
        "auth enabled:   {}",
        bool_text(object.get("authEnabled"))
    )];
    lines.extend(format_api_key_network_lines(object));
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() {
        lines.push("(none)".to_string());
        return lines;
    }
    for item in items {
        if let Some(item) = item.as_object() {
            lines.push(summarize_api_key(item));
        }
    }
    lines
}

/// Non-local listen state, global source allowlist and LAN entry points.
fn format_api_key_network_lines(object: &Map<String, Value>) -> Vec<String> {
    let host = object
        .get("gatewayListenHost")
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1");
    let port = object
        .get("gatewayListenPort")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let running = object.get("gatewayRunning").and_then(Value::as_bool) == Some(true);
    let lan_addresses = object
        .get("lanAddresses")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|address| !address.trim().is_empty())
                .map(|address| format!("http://{address}:{port}"))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    vec![
        format!(
            "allow remote:   {}",
            bool_text(object.get("allowRemote"))
        ),
        format!(
            "gateway:        {}  {host}:{port}",
            if running { "running" } else { "stopped" }
        ),
        format!(
            "allowed ips:    {}",
            api_key_ips_text(object.get("allowedIps"))
        ),
        format!(
            "lan addresses:  {}",
            if lan_addresses.is_empty() {
                "-".to_string()
            } else {
                lan_addresses.join(", ")
            }
        ),
    ]
}

/// `<name>  <id>  sk-atb-...abcd  [enabled|disabled]  channels=...  ips=...  requests=N tokens=N cost=$...`
fn summarize_api_key(object: &Map<String, Value>) -> String {
    let id = text(object.get("id"));
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut line = if name.is_empty() || name == id {
        id
    } else {
        format!("{name}  {id}")
    };
    line.push_str(&format!("  {}", text(object.get("keyPreview"))));
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line.push_str(&format!("  channels={}", api_key_channels_text(object)));
    line.push_str(&format!("  tools={}", api_key_tools_text(object)));
    line.push_str(&format!(
        "  ips={}",
        api_key_ips_text(object.get("allowedIps"))
    ));
    if let Some(rate_limit) = object.get("rateLimit").and_then(Value::as_object) {
        line.push_str(&format!(
            "  rate-limit={}",
            api_key_rate_limit_summary(rate_limit)
        ));
    }
    if let Some(max_cost) = api_key_max_cost_text(object.get("maxTotalCostUsd")) {
        line.push_str(&format!("  max-cost=${max_cost}"));
    }
    if let Some(max_requests) = api_key_max_requests_value(object.get("maxTotalRequests")) {
        line.push_str(&format!("  max-requests={max_requests}"));
    }
    if let Some(usage) = object.get("usage").and_then(Value::as_object) {
        line.push_str(&format!(
            "  requests={} tokens={} cost=${}",
            count_text(usage.get("requestCount")),
            count_text(usage.get("totalTokens")),
            text(usage.get("totalCostUsd"))
        ));
    }
    line
}

/// One key's full (still masked) view for `plugin api-keys get`.
fn format_api_key_detail(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("id:             {}", text(object.get("id"))),
        format!("name:           {}", text(object.get("name"))),
        format!("preview:        {}", text(object.get("keyPreview"))),
        format!("enabled:        {}", bool_text(object.get("enabled"))),
        format!("channels:       {}", api_key_channels_text(object)),
        format!("tools:          {}", api_key_tools_text(object)),
        format!(
            "allowed ips:    {}",
            api_key_ips_text(object.get("allowedIps"))
        ),
    ];
    if let Some(rate_limit) = object.get("rateLimit").and_then(Value::as_object) {
        lines.push(format!(
            "rate limit:     {}",
            api_key_rate_limit_summary(rate_limit)
        ));
    }
    if let Some(max_cost) = api_key_max_cost_text(object.get("maxTotalCostUsd")) {
        lines.push(format!("max cost:       ${max_cost}"));
    }
    if let Some(max_requests) = api_key_max_requests_value(object.get("maxTotalRequests")) {
        lines.push(format!("max requests:   {max_requests}"));
    }
    if let Some(remark) = object
        .get("remark")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|remark| !remark.is_empty())
    {
        lines.push(format!("remark:         {remark}"));
    }
    if let Some(usage) = object.get("usage").and_then(Value::as_object) {
        lines.extend(api_key_usage_lines(usage));
    }
    lines.push(format!("created:        {}", text(object.get("createdAt"))));
    lines.push(format!("updated:        {}", text(object.get("updatedAt"))));
    lines
}

/// `window=sliding rpm=10 maxConcurrent=2` for an API key's `rateLimit`.
fn api_key_rate_limit_summary(config: &Map<String, Value>) -> String {
    format!(
        "window={} {}",
        text(config.get("windowMode")),
        format_rate_limit_config_dimensions(config)
    )
}

/// Configured `maxTotalCostUsd` text; blank or zero means unlimited.
fn api_key_max_cost_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(Value::Number(number)) => number
            .as_u64()
            .filter(|value| *value > 0)
            .map(|value| value.to_string()),
        _ => None,
    }
}

/// Configured `maxTotalRequests`; zero or missing means unlimited.
fn api_key_max_requests_value(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64).filter(|value| *value > 0)
}

/// `plugin api-keys limit-status`: live rate-limit counters plus quota progress.
fn format_api_key_limit_status(object: &Map<String, Value>) -> Vec<String> {
    let state = if object.get("exhausted").and_then(Value::as_bool) == Some(true) {
        "exhausted"
    } else {
        "available"
    };
    let mut lines = vec![
        format!("key:            {}  [{state}]", text(object.get("apiKeyId"))),
        format!("configured:     {}", bool_text(object.get("configured"))),
    ];
    match object.get("rateLimitConfig").and_then(Value::as_object) {
        Some(config) => lines.push(format!(
            "rate limit:     {}",
            api_key_rate_limit_summary(config)
        )),
        None => lines.push("rate limit:     (none)".to_string()),
    }
    if let Some(overall) = object
        .get("rateLimit")
        .and_then(Value::as_object)
        .and_then(|live| live.get("overall"))
        .and_then(Value::as_object)
    {
        let mut summary = format_rate_limit_subject_dimensions(overall);
        if overall.get("exhausted").and_then(Value::as_bool) == Some(true) {
            summary.push_str(" [exhausted]");
        }
        lines.push(format!("overall:        {summary}"));
    }
    let cost_state = if object
        .get("costQuotaExhausted")
        .and_then(Value::as_bool)
        == Some(true)
    {
        "  [exhausted]"
    } else {
        ""
    };
    let cost_limit = api_key_max_cost_text(object.get("maxTotalCostUsd"))
        .map(|max| format!("${max}"))
        .unwrap_or_else(|| "-".to_string());
    lines.push(format!(
        "cost:           ${} / {cost_limit}{cost_state}",
        text(object.get("totalCostUsd"))
    ));
    let request_state = if object
        .get("requestQuotaExhausted")
        .and_then(Value::as_bool)
        == Some(true)
    {
        "  [exhausted]"
    } else {
        ""
    };
    let request_limit = api_key_max_requests_value(object.get("maxTotalRequests"))
        .map(|max| max.to_string())
        .unwrap_or_else(|| "-".to_string());
    lines.push(format!(
        "requests:       {} / {request_limit}{request_state}",
        count_text(object.get("totalRequests"))
    ));
    lines
}

/// `POST .../rate-limit/reset` response `{ "id": "...", "reset": true }`.
/// Channel rate-limit resets carry `channelId` instead and are handled by
/// `format_rate_limit_human`.
fn format_api_key_reset_lines(object: &Map<String, Value>) -> Option<Vec<String>> {
    if object.get("reset").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let id = object.get("id").and_then(Value::as_str)?;
    Some(vec![
        format!("key:            {id}"),
        "reset:          yes".to_string(),
    ])
}

/// `plugin api-keys ip-bans list`: policy summary plus one line per active ban.
fn format_ip_ban_list(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(policy) = object.get("policy").and_then(Value::as_object) {
        lines.push(ip_ban_policy_line(policy));
    }
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.push(format!("bans:           {}", items.len()));
    if items.is_empty() {
        lines.push("(none)".to_string());
        return lines;
    }
    for item in items {
        if let Some(item) = item.as_object() {
            lines.push(summarize_ip_ban(item));
        }
    }
    lines
}

/// `enabled=yes threshold=100 windowSecs=900 banMinutes=60 exemptLoopback=yes`
fn ip_ban_policy_line(policy: &Map<String, Value>) -> String {
    format!(
        "policy:         enabled={} threshold={} windowSecs={} banMinutes={} exemptLoopback={}",
        bool_text(policy.get("enabled")),
        count_text(policy.get("threshold")),
        count_text(policy.get("windowSecs")),
        count_text(policy.get("banMinutes")),
        bool_text(policy.get("exemptLoopback")),
    )
}

/// `<ip>  source=<source>  scope=<scope>  <permanent|remaining=Ns>  [failures=N]  [reason=...]`
fn summarize_ip_ban(object: &Map<String, Value>) -> String {
    let mut line = format!(
        "{}  source={}  scope={}",
        text(object.get("ip")),
        text(object.get("source")),
        text(object.get("scope")),
    );
    if object.get("permanent").and_then(Value::as_bool) == Some(true) {
        line.push_str("  permanent");
    } else if let Some(remaining) = object.get("remainingSecs").and_then(Value::as_u64) {
        line.push_str(&format!("  remaining={remaining}s"));
    }
    let failures = count_text(object.get("failureCount"));
    if failures > 0 {
        line.push_str(&format!("  failures={failures}"));
    }
    if let Some(reason) = object
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        line.push_str(&format!("  reason={reason}"));
    }
    line
}

/// `PUT .../ip-bans/policy`: the saved gateway brute-force policy.
fn format_ip_ban_policy(object: &Map<String, Value>) -> Vec<String> {
    vec![
        format!("enabled:        {}", bool_text(object.get("enabled"))),
        format!("threshold:      {}", count_text(object.get("threshold"))),
        format!("window seconds: {}", count_text(object.get("windowSecs"))),
        format!("ban minutes:    {}", count_text(object.get("banMinutes"))),
        format!(
            "exempt loopback: {}",
            bool_text(object.get("exemptLoopback"))
        ),
    ]
}

/// `POST .../ip-bans`: the newly created manual ban entry.
fn format_ip_ban_entry(object: &Map<String, Value>) -> Vec<String> {
    let permanent = object.get("permanent").and_then(Value::as_bool) == Some(true);
    let mut lines = vec![
        format!("ip:             {}", text(object.get("ip"))),
        format!("source:         {}", text(object.get("source"))),
        format!("scope:          {}", text(object.get("scope"))),
        format!("permanent:      {}", if permanent { "yes" } else { "no" }),
        format!("failures:       {}", count_text(object.get("failureCount"))),
        format!("banned at:      {}", count_text(object.get("bannedAt"))),
    ];
    if let Some(reason) = object
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("reason:         {reason}"));
    }
    if !permanent {
        if let Some(expires) = object.get("expiresAt").and_then(Value::as_u64) {
            lines.push(format!("expires at:     {expires}"));
        }
        if let Some(remaining) = object.get("remainingSecs").and_then(Value::as_u64) {
            lines.push(format!("remaining:      {remaining}s"));
        }
    }
    lines
}

/// `DELETE .../ip-bans`: unban (`{ removed, ip }`) or clear (`{ removed, all: true }`).
fn format_ip_ban_removal(object: &Map<String, Value>) -> Option<Vec<String>> {
    if object.get("all").and_then(Value::as_bool) == Some(true) {
        let removed = count_text(object.get("removed"));
        return Some(vec![
            "all:            yes".to_string(),
            format!("removed:        {removed} ban(s)"),
        ]);
    }
    let ip = object.get("ip").and_then(Value::as_str)?;
    let removed = object.get("removed").and_then(Value::as_bool)?;
    Some(vec![
        format!("ip:             {ip}"),
        format!("removed:        {}", if removed { "yes" } else { "no" }),
    ])
}

/// `plugin api-keys usage`: the summary plus model/channel breakdowns.
fn format_api_key_usage(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("key:            {}", text(object.get("apiKeyId"))),
        format!("range:          {}", text(object.get("range"))),
    ];
    if let Some(summary) = object.get("summary").and_then(Value::as_object) {
        lines.extend(api_key_usage_lines(summary));
    }
    for (title, field, label_key) in [
        ("by model:", "byModel", "id"),
        ("by channel:", "byChannel", "label"),
    ] {
        let rows = object
            .get(field)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        lines.push(title.to_string());
        for row in rows {
            let Some(row) = row.as_object() else {
                continue;
            };
            lines.push(format!(
                "  {}  requests={} tokens={} cost=${}",
                text(row.get(label_key)),
                count_text(row.get("requestCount")),
                count_text(row.get("totalTokens")),
                text(row.get("totalCostUsd"))
            ));
        }
    }
    lines
}

fn api_key_usage_lines(usage: &Map<String, Value>) -> Vec<String> {
    vec![
        format!(
            "requests:       {} ({} ok)",
            count_text(usage.get("requestCount")),
            count_text(usage.get("successCount"))
        ),
        format!(
            "tokens:         in={} out={} cache-read={} cache-write={} total={}",
            count_text(usage.get("inputTokens")),
            count_text(usage.get("outputTokens")),
            count_text(usage.get("cacheReadTokens")),
            count_text(usage.get("cacheCreationTokens")),
            count_text(usage.get("totalTokens"))
        ),
        format!("cost:           ${}", text(usage.get("totalCostUsd"))),
        format!("last used:      {}", text(usage.get("lastUsedAt"))),
    ]
}

/// Non-empty string entries of a JSON array field.
fn api_key_string_list(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| !item.trim().is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

/// Model channel scope: `all`, `none` or the allowed channel ids. Responses
/// from servers that predate `channelScope` only carry `allowedChannelIds`,
/// where an empty list meant every channel.
fn api_key_channels_text(object: &Map<String, Value>) -> String {
    let channels = api_key_string_list(object.get("allowedChannelIds"));
    match object.get("channelScope").and_then(Value::as_str) {
        Some("all") => "all".to_string(),
        Some("none") => "none".to_string(),
        Some("selected") => {
            if channels.is_empty() {
                "none".to_string()
            } else {
                channels.join(", ")
            }
        }
        _ => {
            if channels.is_empty() {
                "all".to_string()
            } else {
                channels.join(", ")
            }
        }
    }
}

/// MCP tool scope: `all`, `none` or the allowed tool names. Responses from
/// servers that predate `toolScope` allowed every tool unless the legacy list
/// was non-empty, or the key was restricted to specific channels (which denied
/// MCP tool access unless `channelScope` explicitly says `all`).
fn api_key_tools_text(object: &Map<String, Value>) -> String {
    let tools = api_key_string_list(object.get("allowedToolNames"));
    match object.get("toolScope").and_then(Value::as_str) {
        Some("all") => "all".to_string(),
        Some("none") => "none".to_string(),
        Some("selected") => {
            if tools.is_empty() {
                "none".to_string()
            } else {
                tools.join(", ")
            }
        }
        _ => {
            if !tools.is_empty() {
                tools.join(", ")
            } else if !api_key_string_list(object.get("allowedChannelIds")).is_empty()
                && object.get("channelScope").and_then(Value::as_str) != Some("all")
            {
                "none".to_string()
            } else {
                "all".to_string()
            }
        }
    }
}

/// Empty `allowedIps` means any source address (loopback is always exempt).
fn api_key_ips_text(value: Option<&Value>) -> String {
    let ips = value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|ip| !ip.trim().is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if ips.is_empty() {
        "any".to_string()
    } else {
        ips.join(", ")
    }
}

fn count_text(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

fn format_routing_object_human(value: &Value, object: &Map<String, Value>) -> Option<String> {
    if object.contains_key("referencedRouteCount") && !object.contains_key("name") {
        // `channel delete` returns only `id` + `referencedRouteCount`.
        return Some(format!(
            "deleted:        {}  routes={}",
            text(object.get("id")),
            object
                .get("referencedRouteCount")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ));
    }
    if object.contains_key("referencedRouteCount")
        || (object.contains_key("targets") && object.contains_key("modelId"))
        || (object.contains_key("success") && object.contains_key("modelId"))
    {
        return Some(summarize_item(value));
    }
    None
}

fn non_blank_value(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// One sticky-session row for `route sticky-list`:
/// `<sessionKey>  model=<modelId>  target=<targetId>  provider=<name> (<id>)  ...`.
fn summarize_sticky_session(session: &Map<String, Value>) -> String {
    let provider_id = text(session.get("providerId"));
    let provider_name = non_blank_value(session.get("providerName"));
    let mut line = text(session.get("sessionKey"));
    line.push_str(&format!("  model={}", text(session.get("modelId"))));
    line.push_str(&format!("  target={}", text(session.get("targetId"))));
    match provider_name.filter(|name| *name != provider_id) {
        Some(name) => line.push_str(&format!("  provider={name} ({provider_id})")),
        None => line.push_str(&format!("  provider={provider_id}")),
    }
    line.push_str(&format!(
        "  targetModel={}",
        text(session.get("targetModel"))
    ));
    if let Some(account) = non_blank_value(session.get("accountDisplayName"))
        .or_else(|| non_blank_value(session.get("accountKey")))
    {
        line.push_str(&format!("  account={account}"));
    }
    if let Some(api_key) = non_blank_value(session.get("apiKeyName"))
        .or_else(|| non_blank_value(session.get("apiKeyId")))
    {
        line.push_str(&format!("  apiKey={api_key}"));
    }
    line.push_str(&format!(
        "  hits={}  remaining={}s",
        session.get("hitCount").and_then(Value::as_u64).unwrap_or(0),
        session.get("remainingSecs").and_then(Value::as_u64).unwrap_or(0)
    ));
    let candidates = session
        .get("rebindCandidates")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    line.push_str(&format!("  candidates={candidates}"));
    line
}

fn format_sticky_snapshot(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("sticky mode:    {}", text(object.get("stickyMode"))),
        format!(
            "sticky ttl:     {}s",
            object
                .get("stickyTtlSecs")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
        format!(
            "sessions:       {}",
            object
                .get("totalCount")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
    ];
    let sessions = object
        .get("sessions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if sessions.is_empty() {
        lines.push("(none)".to_string());
        return lines;
    }
    for session in sessions.iter().filter_map(Value::as_object) {
        lines.push(summarize_sticky_session(session));
    }
    lines
}

fn format_sticky_session_view(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("session:        {}", text(object.get("sessionKey"))),
        format!("source:         {}", text(object.get("sessionSource"))),
        format!(
            "model:          {} ({})",
            text(object.get("modelId")),
            non_blank_text(object.get("modelDisplayName"))
        ),
        format!(
            "target:         {} -> {} ({}) / {}",
            text(object.get("targetId")),
            non_blank_text(object.get("providerName")),
            text(object.get("providerId")),
            text(object.get("targetModel"))
        ),
        format!(
            "sticky mode:    {}",
            text(object.get("effectiveStickyMode"))
        ),
        format!(
            "hits:           {}   remaining={}s",
            object.get("hitCount").and_then(Value::as_u64).unwrap_or(0),
            object
                .get("remainingSecs")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
    ];
    if let Some(account) = non_blank_value(object.get("accountDisplayName"))
        .or_else(|| non_blank_value(object.get("accountKey")))
    {
        lines.push(format!("account:        {account}"));
    }
    if let Some(api_key) = non_blank_value(object.get("apiKeyName"))
        .or_else(|| non_blank_value(object.get("apiKeyId")))
    {
        lines.push(format!("api key:        {api_key}"));
    }
    let candidates = object
        .get("rebindCandidates")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if candidates.is_empty() {
        lines.push("candidates:     (none)".to_string());
    } else {
        lines.push(format!("candidates:     {}", candidates.len()));
        for candidate in candidates.iter().filter_map(Value::as_object) {
            let provider_id = text(candidate.get("providerId"));
            let provider_name = non_blank_value(candidate.get("providerName"));
            let provider = match provider_name.filter(|name| *name != provider_id) {
                Some(name) => format!("{name} ({provider_id})"),
                None => provider_id,
            };
            let mut detail = format!(
                "  {}  provider={provider}  model={}  priority={}  weight={}",
                text(candidate.get("targetId")),
                text(candidate.get("targetModel")),
                candidate.get("priority").and_then(Value::as_i64).unwrap_or(0),
                candidate.get("weight").and_then(Value::as_u64).unwrap_or(0),
            );
            if candidate.get("cooling").and_then(Value::as_bool) == Some(true) {
                detail.push_str("  [cooling]");
            }
            if candidate.get("rateLimitExhausted").and_then(Value::as_bool) == Some(true) {
                detail.push_str("  [rate-limited]");
            }
            lines.push(detail);
        }
    }
    lines
}

/// `<account>  [<displayName>]  provider=<id>  auth=<type>  [enabled|disabled]  sort=<n>`
/// for `plugin accounts` and `plugin account-reorder` rows.
fn summarize_plugin_account_summary(object: &Map<String, Value>) -> String {
    let account = text(object.get("account"));
    let mut line = account.clone();
    if let Some(display_name) = object
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != account)
    {
        line.push_str(&format!("  {display_name}"));
    }
    line.push_str(&format!(
        "  provider={}  auth={}",
        text(object.get("provider")),
        text(object.get("authType"))
    ));
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line.push_str(&format!("  sort={}", text(object.get("sortIndex"))));
    line
}

/// True for one `TaskScriptRecord` returned by `plugin tasks scripts ...`.
fn is_task_script_record(object: &Map<String, Value>) -> bool {
    object.contains_key("defaultSchedule") && object.contains_key("defaultTimeoutSecs")
}

/// True for one `ScheduledTaskView` returned by `plugin tasks ...`.
fn is_task_view(object: &Map<String, Value>) -> bool {
    object.contains_key("schedule")
        && object.contains_key("timeoutSecs")
        && object.contains_key("savedSecrets")
}

/// `cron <expr> (<timezone>)` or `every <N> min`.
fn task_schedule_text(schedule: Option<&Value>) -> String {
    let Some(schedule) = schedule.and_then(Value::as_object) else {
        return "-".to_string();
    };
    match schedule.get("kind").and_then(Value::as_str) {
        Some("cron") => {
            let expr = schedule
                .get("expr")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match schedule
                .get("timezone")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|timezone| !timezone.is_empty())
            {
                Some(timezone) => format!("cron {expr} ({timezone})"),
                None => format!("cron {expr}"),
            }
        }
        Some("interval") => format!(
            "every {} min",
            schedule
                .get("minutes")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
        Some(kind) => kind.to_string(),
        None => "-".to_string(),
    }
}

fn task_string_list_text(value: Option<&Value>) -> String {
    let items: Vec<&str> = value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(",")
    }
}

fn task_object_keys(value: Option<&Value>, only_true: bool) -> Vec<String> {
    value
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter(|(_, value)| !only_true || value.as_bool() != Some(false))
                .map(|(key, _)| key.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn task_keys_text(keys: &[String]) -> String {
    if keys.is_empty() {
        "-".to_string()
    } else {
        keys.join(",")
    }
}

fn non_blank_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        Some(Value::String(_)) | Some(Value::Null) | None => "-".to_string(),
        Some(other) => other.to_string(),
    }
}

/// `<id>  <name>  v<version>  [enabled|disabled]  schedule=...  timeout=Ns  domains=...  notify=allowed|blocked`
fn summarize_task_script(object: &Map<String, Value>) -> String {
    let id = text(object.get("id"));
    let mut line = id.clone();
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !name.is_empty() && name != id {
        line.push_str(&format!("  {name}"));
    }
    line.push_str(&format!("  v{}", text(object.get("version"))));
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line.push_str(&format!(
        "  schedule={}",
        task_schedule_text(object.get("defaultSchedule"))
    ));
    if let Some(timeout_secs) = object.get("defaultTimeoutSecs").and_then(Value::as_u64) {
        line.push_str(&format!("  timeout={timeout_secs}s"));
    }
    line.push_str(&format!(
        "  domains={}",
        task_string_list_text(object.get("domains"))
    ));
    line.push_str(match object.get("notifyAllowed").and_then(Value::as_bool) {
        Some(false) => "  notify=blocked",
        _ => "  notify=allowed",
    });
    line
}

fn format_task_script_detail(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![format!("script:         {}", summarize_task_script(object))];
    let description = object
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !description.is_empty() {
        lines.push(format!("description:    {description}"));
    }
    let field_keys = |key: &str, item_key: &str| -> String {
        object
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get(item_key).and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|items| !items.is_empty())
            .unwrap_or_else(|| "-".to_string())
    };
    lines.push(format!("fields:         {}", field_keys("fields", "key")));
    lines.push(format!("actions:        {}", field_keys("actions", "id")));
    lines.push(format!(
        "status fields:  {}",
        field_keys("statusFields", "key")
    ));
    lines.push(format!(
        "declares notify: {}",
        bool_text(object.get("declaresNotify"))
    ));
    if let Some(body) = object.get("scriptBody").and_then(Value::as_str) {
        lines.push(format!("script body:    {} bytes", body.len()));
    }
    lines
}

/// Short task proxy label for human output: `None` when the task inherits the
/// global app proxy, otherwise `system` / `direct` or `profile:<proxyId>`.
fn task_proxy_selection_text(object: &Map<String, Value>) -> Option<String> {
    let selection = object.get("proxySelection").and_then(Value::as_object)?;
    let mode = selection
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if mode.is_empty() || mode.eq_ignore_ascii_case("inherit") {
        return None;
    }
    if mode.eq_ignore_ascii_case("profile") {
        let proxy_id = selection
            .get("proxyId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !proxy_id.is_empty() {
            return Some(format!("profile:{proxy_id}"));
        }
    }
    Some(mode.to_ascii_lowercase())
}

/// `<id>  <name>  [enabled|disabled]  schedule=...  timeout=Ns  domains=...  notify=...`
fn summarize_task_view(object: &Map<String, Value>) -> String {
    let id = text(object.get("id"));
    let mut line = id.clone();
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !name.is_empty() && name != id {
        line.push_str(&format!("  {name}"));
    }
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line.push_str(&format!(
        "  schedule={}",
        task_schedule_text(object.get("schedule"))
    ));
    if let Some(jitter_minutes) = object.get("jitterMinutes").and_then(Value::as_u64) {
        if jitter_minutes > 0 {
            line.push_str(&format!(" ±{jitter_minutes}m"));
        }
    }
    if let Some(timeout_secs) = object.get("timeoutSecs").and_then(Value::as_u64) {
        line.push_str(&format!("  timeout={timeout_secs}s"));
    }
    line.push_str(&format!(
        "  domains={}",
        task_string_list_text(object.get("domains"))
    ));
    line.push_str(match object.get("notifyAllowed").and_then(Value::as_bool) {
        Some(false) => "  notify=blocked",
        _ => "  notify=allowed",
    });
    if let Some(script_id) = object
        .get("scriptId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|script_id| !script_id.is_empty())
    {
        line.push_str(&format!("  script={script_id}"));
    }
    if let Some(runner) = object
        .get("runner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|runner| !runner.is_empty())
    {
        line.push_str(&format!("  runner={runner}"));
    }
    if let Some(status) = object
        .get("lastStatus")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|status| !status.is_empty())
    {
        line.push_str(&format!("  last={status}"));
    }
    if let Some(proxy) = task_proxy_selection_text(object) {
        line.push_str(&format!("  proxy={proxy}"));
    }
    let secrets = task_object_keys(object.get("savedSecrets"), true);
    if !secrets.is_empty() {
        line.push_str(&format!("  secrets={}", secrets.join(",")));
    }
    line
}

fn format_task_view_detail(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![format!("task:           {}", summarize_task_view(object))];
    let description = object
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !description.is_empty() {
        lines.push(format!("description:    {description}"));
    }
    let values = task_object_keys(object.get("values"), false);
    if !values.is_empty() {
        lines.push(format!("values:         {}", values.join(",")));
    }
    let secrets = task_object_keys(object.get("savedSecrets"), true);
    if !secrets.is_empty() {
        lines.push(format!("secrets:        {}", secrets.join(",")));
    }
    if object
        .get("notifyOnFailure")
        .and_then(Value::as_bool)
        .is_some()
    {
        lines.push(format!(
            "failure alert:  {}",
            bool_text(object.get("notifyOnFailure"))
        ));
    }
    if let Some(max_retries) = object.get("maxRetries").and_then(Value::as_u64) {
        lines.push(format!("max retries:    {max_retries}"));
    }
    if let Some(retry_delay_minutes) = object.get("retryDelayMinutes").and_then(Value::as_u64) {
        lines.push(format!("retry delay:    {retry_delay_minutes} min"));
    }
    if let Some(jitter_minutes) = object
        .get("jitterMinutes")
        .and_then(Value::as_u64)
        .filter(|minutes| *minutes > 0)
    {
        lines.push(format!("jitter:         ±{jitter_minutes} min"));
    }
    if let Some(proxy) = task_proxy_selection_text(object) {
        lines.push(format!("proxy:          {proxy}"));
    }
    if let Some(consecutive_failures) = object.get("consecutiveFailures").and_then(Value::as_u64) {
        lines.push(format!("consecutive:    {consecutive_failures}"));
    }
    for (label, key) in [("last message:", "lastMessage"), ("last error:", "lastError")] {
        if let Some(value) = object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("{label:<14}  {value}"));
        }
    }
    lines
}

fn format_task_outcome_result(object: &Map<String, Value>) -> Vec<String> {
    let Some(outcome) = object.get("outcome").and_then(Value::as_object) else {
        return vec!["outcome:        -".to_string()];
    };
    let duration_ms = outcome
        .get("durationMs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut lines = vec![
        format!("status:         {}", text(outcome.get("status"))),
        format!("success:        {}", bool_text(outcome.get("success"))),
        format!("duration:       {duration_ms}ms"),
        format!("message:        {}", non_blank_text(outcome.get("message"))),
        format!("error:          {}", non_blank_text(outcome.get("error"))),
        format!("output:         {}", non_blank_text(outcome.get("output"))),
    ];
    if let Some(task) = object.get("task").and_then(Value::as_object) {
        lines.push(format!("task:           {}", summarize_task_view(task)));
    }
    if let Some(storage) = object.get("storage").and_then(Value::as_object) {
        let keys: Vec<String> = storage.keys().cloned().collect();
        lines.push(format!("storage keys:   {}", task_keys_text(&keys)));
    }
    lines
}

fn format_task_script_parse_result(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = match object.get("script").and_then(Value::as_object) {
        Some(script) => format_task_script_detail(script),
        None => vec!["script:         -".to_string()],
    };
    let raw_bytes = object
        .get("rawScript")
        .and_then(Value::as_str)
        .map(str::len)
        .unwrap_or(0);
    lines.push(format!("raw script:     {raw_bytes} bytes"));
    lines
}

fn format_task_cron_preview(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![format!(
        "valid:          {}",
        bool_text(object.get("valid"))
    )];
    if let Some(error) = object
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        lines.push(format!("error:          {error}"));
    }
    let next_runs = object
        .get("nextRuns")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if next_runs.is_empty() {
        lines.push("next runs:      (none)".to_string());
    } else {
        lines.push("next runs:".to_string());
        for next_run in next_runs {
            lines.push(format!("  {next_run}"));
        }
    }
    lines
}

fn summarize_task_notify_channel(channel: &Map<String, Value>) -> String {
    let id = text(channel.get("id"));
    let kind = text(channel.get("kind"));
    let mut line = format!("  {id}  {kind}");
    let name = channel
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !name.is_empty() && name != id {
        line.push_str(&format!("  {name}"));
    }
    line.push_str(match channel.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    for (label, key) in [
        ("hasSecret", "hasSecret"),
        ("hasHeaders", "hasHeaders"),
        ("hasBotToken", "hasBotToken"),
        ("hasDeviceKey", "hasDeviceKey"),
    ] {
        if let Some(value) = channel.get(key).and_then(Value::as_bool) {
            line.push_str(&format!("  {label}={}", if value { "yes" } else { "no" }));
        }
    }
    let header_names: Vec<&str> = channel
        .get("headerNames")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !header_names.is_empty() {
        line.push_str(&format!("  headerNames={}", header_names.join(",")));
    }
    let non_empty = |key: &str| {
        channel
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    if matches!(kind.as_str(), "wecom" | "dingtalk") {
        if let Some(format) = non_empty("messageFormat") {
            line.push_str(&format!("  format={format}"));
            if format == "text" {
                if let Some(strip_markdown) = channel.get("stripMarkdown").and_then(Value::as_bool) {
                    line.push_str(&format!(
                        "  stripMarkdown={}",
                        if strip_markdown { "yes" } else { "no" }
                    ));
                }
            }
        }
    }
    match kind.as_str() {
        "telegram" => {
            if let Some(chat_id) = non_empty("chatId") {
                line.push_str(&format!("  chatId={chat_id}"));
            }
        }
        "bark" => {
            for (label, key) in [
                ("serverUrl", "serverUrl"),
                ("group", "group"),
                ("sound", "sound"),
            ] {
                if let Some(value) = non_empty(key) {
                    line.push_str(&format!("  {label}={value}"));
                }
            }
        }
        _ => {
            if let Some(url) = non_empty("url") {
                line.push_str(&format!("  url={url}"));
            }
        }
    }
    line
}

fn format_task_notify_settings(object: &Map<String, Value>) -> Vec<String> {
    let desktop_enabled = object
        .get("desktop")
        .and_then(|desktop| desktop.get("enabled"))
        .and_then(Value::as_bool);
    let mut lines = vec![format!(
        "desktop:        {}",
        match desktop_enabled {
            Some(true) => "enabled",
            Some(false) => "disabled",
            None => "-",
        }
    )];
    let channels = object
        .get("channels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.push(format!("channels:       {}", channels.len()));
    if channels.is_empty() {
        lines.push("  (none)".to_string());
    }
    for channel in channels {
        match channel.as_object() {
            Some(channel) => lines.push(summarize_task_notify_channel(channel)),
            None => lines.push(format!("  {channel}")),
        }
    }
    lines
}

fn format_task_notify_test(object: &Map<String, Value>) -> Vec<String> {
    vec![
        format!("channel:        {}", text(object.get("channel"))),
        format!("ok:             {}", bool_text(object.get("ok"))),
        format!("message:        {}", non_blank_text(object.get("message"))),
    ]
}

fn format_task_captcha_settings(object: &Map<String, Value>) -> Vec<String> {
    let line = |label: &str, value: String| format!("{label:<16}{value}");
    let enabled = match object.get("enabled").and_then(Value::as_bool) {
        Some(true) => "enabled",
        Some(false) => "disabled",
        None => "-",
    };
    let selection = object.get("proxySelection").and_then(Value::as_object);
    let proxy_mode = selection
        .and_then(|selection| selection.get("mode"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .unwrap_or("-");
    let proxy_profile = selection
        .and_then(|selection| selection.get("proxyId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("-");
    let mut lines = vec![
        line("enabled:", enabled.to_string()),
        line("proxy mode:", proxy_mode.to_string()),
        line("proxy profile:", proxy_profile.to_string()),
    ];
    let services = object
        .get("services")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if services.is_empty() {
        lines.push(line("services:", "(none)".to_string()));
        return lines;
    }
    lines.push(line("services:", services.len().to_string()));
    for (index, service) in services.iter().enumerate() {
        let Some(service) = service.as_object() else {
            continue;
        };
        let preset = service
            .get("preset")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|preset| !preset.is_empty())
            .unwrap_or("-");
        let enabled = match service.get("enabled").and_then(Value::as_bool) {
            Some(true) => "true",
            Some(false) => "false",
            None => "-",
        };
        let mut capabilities: Vec<&str> = Vec::new();
        if service
            .get("turnstile")
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            capabilities.push("turnstile");
        }
        if service
            .get("cfClearance")
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            capabilities.push("cf_clearance");
        }
        let capabilities = if capabilities.is_empty() {
            "none".to_string()
        } else {
            capabilities.join(",")
        };
        let has_api_key = match service.get("hasApiKey").and_then(Value::as_bool) {
            Some(true) => "true",
            Some(false) => "false",
            None => "-",
        };
        let probe = match service
            .get("probe")
            .and_then(|value| value.get("enabled"))
            .and_then(Value::as_bool)
        {
            Some(true) => "true",
            Some(false) => "false",
            None => "-",
        };
        let timeout = service
            .get("timeoutSecs")
            .and_then(Value::as_u64)
            .map(|seconds| format!("{seconds}s"))
            .unwrap_or_else(|| "-".to_string());
        lines.push(format!(
            "  #{} {} {} [{}] enabled={} capabilities={} probe={} hasApiKey={} timeout={} baseUrl={}",
            index + 1,
            non_blank_text(service.get("id")),
            non_blank_text(service.get("name")),
            preset,
            enabled,
            capabilities,
            probe,
            has_api_key,
            timeout,
            non_blank_text(service.get("baseUrl")),
        ));
    }
    lines
}

fn format_captcha_number(value: &Value) -> String {
    match value.as_f64() {
        Some(number) if number.fract() == 0.0 => format!("{number:.0}"),
        Some(number) => format!("{number}"),
        None => value.to_string(),
    }
}

fn format_task_captcha_test(object: &Map<String, Value>) -> Vec<String> {
    let line = |label: &str, value: String| format!("{label:<16}{value}");
    let ok = match object.get("ok").and_then(Value::as_bool) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    };
    let mut lines = vec![line("ok:", ok.to_string())];
    if let Some(service_id) = object
        .get("serviceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        lines.push(line("service id:", service_id.to_string()));
    }
    if object.get("probeSkipped").and_then(Value::as_bool) == Some(true) {
        lines.push(line(
            "probe:",
            "probe skipped (template/JSONPath syntax validated)".to_string(),
        ));
    }
    if let Some(message) = object
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        lines.push(line("message:", message.to_string()));
    }
    if let Some(error_code) = object
        .get("errorCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty())
    {
        lines.push(line("error code:", error_code.to_string()));
    }
    if let Some(balance) = object.get("balance").and_then(Value::as_object) {
        for (key, label) in [
            ("balance", "balance:"),
            ("quotaTotal", "quota total:"),
            ("quotaUsed", "quota used:"),
            ("dailyLimit", "daily limit:"),
            ("dailyUsed", "daily used:"),
        ] {
            if let Some(number) = balance.get(key).filter(|number| !number.is_null()) {
                lines.push(line(label, format_captcha_number(number)));
            }
        }
    }
    lines
}

fn format_task_notify_send(object: &Map<String, Value>) -> Vec<String> {
    let line = |label: &str, value: String| format!("{label:<16}{value}");
    let sent = object.get("sent").and_then(Value::as_bool).unwrap_or(false);
    let channels = string_list(object.get("channels"));
    let errors = string_list(object.get("errors"));
    let mut lines = vec![line("sent:", if sent { "yes" } else { "no" }.to_string())];
    if sent {
        lines.push(line(
            "channels:",
            if channels.is_empty() {
                "(none)".to_string()
            } else {
                channels.join(", ")
            },
        ));
    } else if !channels.is_empty() {
        lines.push(line("channels:", channels.join(", ")));
    }
    if errors.is_empty() {
        if !sent {
            lines.push(line(
                "note:",
                "no notification channels are configured or enabled".to_string(),
            ));
        }
    } else {
        lines.push(line("errors:", errors.len().to_string()));
        for error in errors {
            lines.push(format!("  {error}"));
        }
    }
    lines
}

/// The exported `.task.js` content when the response is `{ filename, content }`.
fn task_export_content(object: &Map<String, Value>) -> Option<&str> {
    if object.get("filename").and_then(Value::as_str).is_some() {
        object.get("content").and_then(Value::as_str)
    } else {
        None
    }
}

/// Human output for the plugin task, task-script and notification routes.
/// Returns `None` for other shapes so `print_human` keeps its fallbacks.
fn format_plugin_tasks_human(object: &Map<String, Value>) -> Option<Vec<String>> {
    if object.get("script").is_some_and(Value::is_object) && object.contains_key("rawScript") {
        return Some(format_task_script_parse_result(object));
    }
    if object.get("outcome").is_some_and(Value::is_object) {
        return Some(format_task_outcome_result(object));
    }
    if object.contains_key("valid") && object.contains_key("nextRuns") {
        return Some(format_task_cron_preview(object));
    }
    if object.get("sent").is_some_and(Value::is_boolean)
        && object.get("channels").is_some_and(Value::is_array)
    {
        return Some(format_task_notify_send(object));
    }
    if object.get("desktop").is_some_and(Value::is_object)
        && object.get("channels").is_some_and(Value::is_array)
    {
        return Some(format_task_notify_settings(object));
    }
    if object.len() == 3
        && object.contains_key("channel")
        && object.contains_key("ok")
        && object.contains_key("message")
    {
        return Some(format_task_notify_test(object));
    }
    if object.get("enabled").is_some_and(Value::is_boolean)
        && object.get("proxySelection").is_some_and(Value::is_object)
        && object.get("services").is_some_and(Value::is_array)
    {
        return Some(format_task_captcha_settings(object));
    }
    if object.get("ok").is_some_and(Value::is_boolean)
        && object.contains_key("errorCode")
        && object.contains_key("balance")
        && !object.contains_key("channel")
    {
        return Some(format_task_captcha_test(object));
    }
    if object.contains_key("exportedPath") && object.contains_key("bytes") {
        return Some(vec![format!(
            "exported:       {} ({} bytes)",
            text(object.get("exportedPath")),
            object.get("bytes").and_then(Value::as_u64).unwrap_or(0)
        )]);
    }
    if is_task_script_record(object) {
        return Some(format_task_script_detail(object));
    }
    if is_task_view(object) {
        return Some(format_task_view_detail(object));
    }
    None
}

fn summarize_item(item: &Value) -> String {
    let object = match item.as_object() {
        Some(object) => object,
        None => return item.to_string(),
    };
    if is_task_script_record(object) {
        return summarize_task_script(object);
    }
    if is_task_view(object) {
        return summarize_task_view(object);
    }
    // MCP server list rows, MCP runtime tools and MCP sync result items.
    if object.contains_key("server_type")
        && object.contains_key("server_config")
        && object.contains_key("enabled_tools")
    {
        return summarize_mcp_server(object);
    }
    if object.contains_key("supports_mcp") && object.contains_key("mcp_config_path") {
        return summarize_runtime_tool(object);
    }
    if object.contains_key("tool")
        && object.contains_key("success")
        && object.contains_key("error_message")
    {
        return summarize_mcp_sync_result_item(object);
    }
    // Model routing / custom channel shapes.
    if object.contains_key("referencedRouteCount") {
        return summarize_custom_channel(object);
    }
    if object.contains_key("targetId")
        && object.contains_key("request")
        && object.contains_key("response")
    {
        return summarize_test_run(object);
    }
    if object.contains_key("success") && object.contains_key("modelId") {
        return summarize_channel_test(object);
    }
    if object.contains_key("targets") && object.contains_key("modelId") {
        return summarize_model_route(object);
    }
    if object.contains_key("input_cost_per_million") && object.contains_key("model_id") {
        return summarize_model_pricing(object);
    }
    // Plugin diagnostics carry their own shapes; summarize them by their
    // stable human fields instead of the generic id/name fallback.
    if object.contains_key("lastOutcome") {
        return summarize_gateway_hook(object);
    }
    if object.contains_key("panelId") {
        return summarize_panel(object);
    }
    if object.contains_key("menu") {
        return summarize_action(object);
    }
    if object.contains_key("mcpName") {
        return summarize_tool(item);
    }
    if object.contains_key("readerId") && object.contains_key("runtime") {
        return summarize_reader(object);
    }
    if object.contains_key("requiresAccessToken") && object.contains_key("defaultHosts") {
        return summarize_usage_template(object);
    }
    if object.contains_key("channelId") && object.contains_key("entries") {
        return summarize_channel_quota(object);
    }
    if object.contains_key("central_path")
        && object.contains_key("source_type")
        && object.contains_key("enabled_tools")
    {
        return summarize_managed_skill(object);
    }
    if object.contains_key("account")
        && object.contains_key("provider")
        && object.contains_key("authType")
    {
        return summarize_plugin_account_summary(object);
    }
    let id = [
        "id",
        "providerKey",
        "providerId",
        "key",
        "cliKey",
        "pluginId",
    ]
    .iter()
    .find_map(|key| object.get(*key).and_then(Value::as_str))
    .unwrap_or("?");
    let mut line = id.to_string();
    let name = ["displayName", "name", "packageName"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str));
    if let Some(name) = name {
        if name != id {
            line.push_str(&format!("  {name}"));
        }
    }
    // Plugin provider rows carry their channel tags on the row; render them
    // with the same compact `tags=a,b` suffix as custom channels.
    let is_plugin_provider_row = object.contains_key("id")
        && (object.contains_key("spec")
            || object.contains_key("signedIn")
            || object.contains_key("accounts")
            || object.contains_key("models"));
    if is_plugin_provider_row {
        if let Some(tags) = tags_summary_suffix(object) {
            line.push_str(&tags);
        }
    }
    if object.get("isApplied").and_then(Value::as_bool) == Some(true)
        || object.get("is_applied").and_then(Value::as_bool) == Some(true)
    {
        line.push_str("  [applied]");
    }
    if object.get("hasApiKey").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [key set]");
    }
    if let Some(kind) = object.get("kind").and_then(Value::as_str) {
        line.push_str(&format!("  ({kind})"));
    }
    let current = object
        .get("currentVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let latest = object
        .get("latestVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !current.is_empty() && !latest.is_empty() {
        line.push_str(&format!("  v{current} -> v{latest}"));
    }
    if let Some(status) = object.get("status").and_then(Value::as_str) {
        line.push_str(&format!("  [{status}]"));
    }
    if let Some(message) = object.get("message").and_then(Value::as_str) {
        if !message.trim().is_empty() {
            line.push_str(&format!("  {message}"));
        }
    }
    line
}

/// `<mcpName>  [<pluginName>]  <description>` for `plugin tools`.
fn summarize_tool(tool: &Value) -> String {
    let name = text(tool.get("mcpName"));
    let plugin = text(tool.get("pluginName"));
    let description = tool
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if description.is_empty() {
        format!("{name}  [{plugin}]")
    } else {
        format!("{name}  [{plugin}]  {description}")
    }
}

/// `<pluginName>  <menu>/<id>  <title>` for `plugin actions`.
fn summarize_action(object: &Map<String, Value>) -> String {
    format!(
        "{}  {}/{}  {}",
        text(object.get("pluginName")),
        text(object.get("menu")),
        text(object.get("id")),
        text(object.get("title"))
    )
}

/// `<pluginName>  <slot>/<panelId>  <title>` for `plugin panels`.
fn summarize_panel(object: &Map<String, Value>) -> String {
    format!(
        "{}  {}/{}  {}",
        text(object.get("pluginName")),
        text(object.get("slot")),
        text(object.get("panelId")),
        text(object.get("title"))
    )
}

/// `<pluginId>/<readerId>  runtime=<runtime>  [ready|missing]
/// [plugin enabled|plugin disabled]  targets=<state>:<tool>/<source>,...  <entry>`
/// for `reader list`.
///
/// Target states come from the backend resolver: `active` targets are served by
/// this reader, `shadowed` ones are taken by an earlier enabled plugin
/// (`-><pluginId>`), `disabled` targets belong to a disabled plugin and
/// `unsupported` targets have no host parser.
fn summarize_reader(object: &Map<String, Value>) -> String {
    let availability = match object.get("runtimeAvailable").and_then(Value::as_bool) {
        Some(true) => "ready",
        _ => "missing",
    };
    let plugin_state = match object.get("pluginEnabled").and_then(Value::as_bool) {
        Some(false) => "plugin disabled",
        _ => "plugin enabled",
    };
    let targets = object
        .get("activeTargets")
        .and_then(Value::as_array)
        .map(|items| {
            let rendered = items
                .iter()
                .filter_map(Value::as_object)
                .map(|item| {
                    let status = text(item.get("status"));
                    let target = format!(
                        "{}/{}",
                        text(item.get("toolKey")),
                        text(item.get("sourceKind"))
                    );
                    if status == "shadowed" {
                        format!("shadowed:{target}->{}", text(item.get("shadowedByPluginId")))
                    } else {
                        format!("{status}:{target}")
                    }
                })
                .collect::<Vec<_>>();
            if rendered.is_empty() {
                "none".to_string()
            } else {
                rendered.join(",")
            }
        })
        .unwrap_or_else(|| "none".to_string());
    format!(
        "{}/{}  runtime={}  [{availability}]  [{plugin_state}]  targets={targets}  {}",
        text(object.get("pluginId")),
        text(object.get("readerId")),
        text(object.get("runtime")),
        text(object.get("entry"))
    )
}

/// `reader probe` prints a stage-by-stage report; operational failures stay
/// in the payload (`ok: false`) instead of becoming a CLI error.
fn format_reader_probe(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("ok:             {}", bool_text(object.get("ok"))),
        format!("stage:          {}", text(object.get("stage"))),
    ];
    if let Some(code) = object
        .get("errorCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty())
    {
        let message = object
            .get("errorMessage")
            .and_then(Value::as_str)
            .unwrap_or_default();
        lines.push(format!("error:          {code}  {message}"));
    }
    lines.push(format!(
        "duration:       {}ms",
        object
            .get("durationMs")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    ));
    if let Some(version) = object.get("protocolVersion").and_then(Value::as_u64) {
        lines.push(format!("protocol:       v{version}"));
    }
    if let Some(path) = object
        .get("runtimePath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        lines.push(format!("runtime:        {path}"));
    }
    let capabilities = string_list(object.get("capabilities"));
    if !capabilities.is_empty() {
        lines.push(format!("capabilities:   {}", capabilities.join(", ")));
    }
    let roots = string_list(object.get("rootPaths"));
    if !roots.is_empty() {
        lines.push(format!("roots:          {}", roots.join(", ")));
    }
    if let Some(count) = object.get("discoveredCount").and_then(Value::as_u64) {
        lines.push(format!("discovered:     {count}"));
    }
    for entry in object
        .get("sampleEntries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        lines.push(format!(
            "  {}/{}  {} bytes",
            text(entry.get("rootId")),
            text(entry.get("relPath")),
            entry.get("size").and_then(Value::as_u64).unwrap_or(0)
        ));
    }
    lines
}

/// `reader runtime-probe` reports the resolved executable; operational
/// failures stay in the payload (`ok: false`) instead of becoming a CLI error.
fn format_reader_runtime_probe(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![format!(
        "status:         {}",
        if object.get("ok").and_then(Value::as_bool) == Some(true) {
            "OK"
        } else {
            "FAILED"
        }
    )];
    for (label, key) in [
        ("version", "version"),
        ("source", "source"),
        ("resolved path", "resolvedPath"),
        ("error", "error"),
    ] {
        if let Some(value) = object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let label = format!("{label}:");
            lines.push(format!("{label:<14}  {value}"));
        }
    }
    lines
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `<pluginName>  calls=N failures=N avg=Xms last=<outcome>` for `plugin hooks`.
fn summarize_gateway_hook(object: &Map<String, Value>) -> String {
    let calls = object.get("calls").and_then(Value::as_u64).unwrap_or(0);
    let failures = object.get("failures").and_then(Value::as_u64).unwrap_or(0);
    let average = object
        .get("avgMillis")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    format!(
        "{}  calls={calls} failures={failures} avg={average:.1}ms last={}",
        text(object.get("pluginName")),
        text(object.get("lastOutcome"))
    )
}

/// `<modelId>  <displayName>  [enabled|disabled]  targets=N  strategy=...`
fn summarize_model_route(object: &Map<String, Value>) -> String {
    let model_id = text(object.get("modelId"));
    let mut line = model_id.clone();
    let display_name = object
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !display_name.is_empty() && display_name != model_id {
        line.push_str(&format!("  {display_name}"));
    }
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    let target_list = object.get("targets").and_then(Value::as_array);
    let targets = target_list.map(Vec::len).unwrap_or(0);
    let conditional = target_list
        .map(|targets| {
            targets
                .iter()
                .filter(|target| {
                    target
                        .get("when")
                        .and_then(|when| when.get("enabled"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);
    if conditional > 0 {
        line.push_str(&format!("  targets={targets} ({conditional} conditional)"));
    } else {
        line.push_str(&format!("  targets={targets}"));
    }
    let strategy = object
        .get("loadBalancerStrategy")
        .and_then(Value::as_str)
        .unwrap_or("default");
    if strategy != "default" {
        line.push_str(&format!("  strategy={strategy}"));
    }
    line
}

/// `<name>  <id>  <protocol>  keys=N  routes=N  [endpoints=N]  [tags=a,b]  [enabled|disabled]`
fn summarize_custom_channel(object: &Map<String, Value>) -> String {
    let id = text(object.get("id"));
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut line = if name.is_empty() || name == id {
        id
    } else {
        format!("{name}  {id}")
    };
    line.push_str(&format!("  {}", text(object.get("protocol"))));
    line.push_str(&format!(
        "  keys={}",
        object
            .get("keyCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    ));
    line.push_str(&format!(
        "  routes={}",
        object
            .get("referencedRouteCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    ));
    if let Some(endpoint_count) = object
        .get("endpoints")
        .and_then(Value::as_array)
        .map(Vec::len)
        .filter(|count| *count > 0)
    {
        line.push_str(&format!("  endpoints={endpoint_count}"));
    }
    if let Some(tags) = tags_summary_suffix(object) {
        line.push_str(&tags);
    }
    line.push_str(match object.get("enabled").and_then(Value::as_bool) {
        Some(false) => "  [disabled]",
        _ => "  [enabled]",
    });
    line
}

/// Detail view for `channel get/create/update`: the summary line plus one line
/// per endpoint override (`protocol`, optional non-empty `baseUrl` and `path`).
fn format_channel_detail(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![summarize_custom_channel(object)];
    let endpoints = object
        .get("endpoints")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if endpoints.is_empty() {
        return lines;
    }
    lines.push("endpoints:".to_string());
    for endpoint in endpoints {
        let Some(endpoint) = endpoint.as_object() else {
            lines.push(format!("  {endpoint}"));
            continue;
        };
        let mut line = format!("  {}", text(endpoint.get("protocol")));
        for (label, key) in [("baseUrl", "baseUrl"), ("path", "path")] {
            if let Some(value) = endpoint
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                line.push_str(&format!("  {label}={value}"));
            }
        }
        lines.push(line);
    }
    lines
}

/// `<id>  <label>  (<category>)  [account]  [needs access token]  hosts=...`
fn summarize_usage_template(object: &Map<String, Value>) -> String {
    let mut line = format!(
        "{}  {}  ({})",
        text(object.get("id")),
        text(object.get("label")),
        text(object.get("category"))
    );
    if object.get("accountScope").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [account]");
    }
    if object
        .get("requiresAccessToken")
        .and_then(Value::as_bool)
        == Some(true)
    {
        line.push_str("  [needs access token]");
    }
    let hosts = string_list(object.get("defaultHosts"));
    if !hosts.is_empty() {
        line.push_str(&format!("  hosts={}", hosts.join(",")));
    }
    line
}

/// `<channelId>  entries=N  [account]  updated=<at>`
fn summarize_channel_quota(object: &Map<String, Value>) -> String {
    let entries = object
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let mut line = format!("{}  entries={entries}", text(object.get("channelId")));
    if object.get("accountScope").and_then(Value::as_bool) == Some(true) {
        line.push_str("  [account]");
    }
    line.push_str(&format!("  updated={}", text(object.get("updatedAt"))));
    line
}

/// One header line plus one line per key/account snapshot for `channel quotas`
/// and `channel refresh-usage`.
fn format_channel_quota_record(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![summarize_channel_quota(object)];
    for entry in object
        .get("entries")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let key_label = entry
            .get("keyPreview")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("account");
        let state = match entry.get("ok").and_then(Value::as_bool) {
            Some(false) => "failed",
            _ if entry.get("stale").and_then(Value::as_bool) == Some(true) => "stale",
            _ => "ok",
        };
        let mut line = format!(
            "  {key_label}  source={}  [{state}]",
            text(entry.get("source"))
        );
        let displays: Vec<&str> = entry
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("display").and_then(Value::as_str))
                    .filter(|text| !text.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if !displays.is_empty() {
            line.push_str(&format!("  {}", displays.join(", ")));
        }
        if let Some(error) = entry
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            line.push_str(&format!("  error={error}"));
        }
        lines.push(line);
    }
    lines
}

/// Human output for `channel detect-usage`: match result plus preview items.
fn format_usage_detect(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("matched:        {}", bool_text(object.get("matched"))),
        format!(
            "template:       {}",
            object
                .get("templateId")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("-")
        ),
        format!("reason:         {}", text(object.get("reason"))),
    ];
    for (label, key) in [("base url", "baseUrl"), ("origin", "origin")] {
        if let Some(value) = object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("{label:<14}  {value}"));
        }
    }
    if let Some(preview) = object.get("preview").and_then(Value::as_object) {
        for item in preview
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if let Some(display) = item.get("display").and_then(Value::as_str) {
                lines.push(format!("preview:        {display}"));
            }
        }
        if let Some(error) = preview
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("preview error:  {error}"));
        }
    }
    lines
}

/// `  tags=a,b` when `tags` contains at least one non-blank string.
fn tags_summary_suffix(object: &Map<String, Value>) -> Option<String> {
    let tags = object.get("tags")?.as_array()?;
    let tags: Vec<&str> = tags
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .collect();
    if tags.is_empty() {
        None
    } else {
        Some(format!("  tags={}", tags.join(",")))
    }
}

/// `<model_id>  <display_name>  in=$1.25/M out=$2.5/M cache-read=$.../M cache-write=$.../M`
fn summarize_model_pricing(object: &Map<String, Value>) -> String {
    let model_id = text(object.get("model_id"));
    let mut line = model_id.clone();
    let display_name = object
        .get("display_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !display_name.is_empty() && display_name != model_id {
        line.push_str(&format!("  {display_name}"));
    }
    line.push_str(&format!(
        "  in=${}/M out=${}/M cache-read=${}/M cache-write=${}/M",
        text(object.get("input_cost_per_million")),
        text(object.get("output_cost_per_million")),
        text(object.get("cache_read_cost_per_million")),
        text(object.get("cache_creation_cost_per_million")),
    ));
    let tier_thresholds = object
        .get("context_tiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tier| tier.get("over_tokens").and_then(Value::as_u64))
        .map(format_context_tier_threshold)
        .collect::<Vec<_>>();
    if !tier_thresholds.is_empty() {
        line.push_str(&format!("  tiers: {}", tier_thresholds.join(",")));
    }
    line
}

fn format_context_tier_threshold(over_tokens: u64) -> String {
    if over_tokens >= 1_000_000 && over_tokens % 10_000 == 0 {
        let whole_millions = over_tokens / 1_000_000;
        let hundredths = (over_tokens % 1_000_000) / 10_000;
        let formatted = format!("{whole_millions}.{hundredths:02}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        format!(">{trimmed}M")
    } else if over_tokens > 0 && over_tokens % 1_000 == 0 {
        format!(">{}K", over_tokens / 1_000)
    } else {
        format!(">{over_tokens}")
    }
}

/// `<modelId>  [exact|fallback]  matched=<row>  in=$.../M out=$.../M ...`
fn summarize_pricing_resolve(object: &Map<String, Value>) -> String {
    format!(
        "{}  [{}]  matched={}  in=${}/M out=${}/M cache-read=${}/M cache-write=${}/M",
        text(object.get("modelId")),
        text(object.get("matchKind")),
        text(object.get("matchedModelId")),
        text(object.get("input")),
        text(object.get("output")),
        text(object.get("cacheRead")),
        text(object.get("cacheWrite")),
    )
}

/// Sync result: inserted count, the source that answered, and every attempt.
/// Human rendering of the read-only dedupe diagnostic report. The JSON form
/// (`--json`) stays the server response; this form leads with the aggregate
/// counts and then names each row's outcome and nearest candidate.
fn format_dedupe_report(object: &Map<String, Value>) -> Vec<String> {
    let number = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let mut lines = vec![
        format!("inspected:      {}", number("totalInspected")),
        format!("matched:        {}", number("matchedCount")),
        format!("unmatched:      {}", number("unmatchedCount")),
        format!(
            "grace window:   -{}s / +{}s",
            object
                .get("windowStartGraceSecs")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            object
                .get("windowEndGraceSecs")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        ),
    ];
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() {
        lines.push("(no session rows in the inspected window)".to_string());
        return lines;
    }
    for item in items {
        let mut line = format!(
            "{}  {}  {}  {}  {}",
            text(item.get("outcome")),
            text(item.get("requestId")),
            text(item.get("appType")),
            text(item.get("model")),
            text(item.get("createdAt"))
        );
        if let Some(reason) = item
            .get("unmatchedReason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
        {
            line.push_str(&format!("  ({reason})"));
        }
        if let Some(proxy_id) = item
            .get("matchedProxyId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|proxy_id| !proxy_id.is_empty())
        {
            line.push_str(&format!("  -> {proxy_id}"));
        }
        lines.push(line);
        for candidate in item
            .get("nearbyCandidates")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let reasons = candidate
                .get("mismatchReasons")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            lines.push(format!(
                "    candidate {}  dt={:+}s  status={}  {}",
                text(candidate.get("proxyRequestId")),
                candidate
                    .get("timeDeltaSecs")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                text(candidate.get("statusCode")),
                if reasons.is_empty() {
                    "no mismatch flags".to_string()
                } else {
                    reasons
                }
            ));
        }
    }
    lines
}

fn format_pricing_sync(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!(
            "inserted:       {}",
            object
                .get("inserted_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
        format!("source:         {}", text(object.get("source_url"))),
    ];
    for attempt in object
        .get("attempts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let error = attempt
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("ok");
        lines.push(format!(
            "attempt:        {}  {error}",
            text(attempt.get("url"))
        ));
    }
    lines
}

fn format_catalog_status(object: &Map<String, Value>) -> Vec<String> {
    let updated_at = object
        .get("updatedAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("never");
    vec![
        format!("source:         {}", text(object.get("source"))),
        format!(
            "providers:      {}",
            count_text(object.get("providerCount"))
        ),
        format!("models:         {}", count_text(object.get("modelCount"))),
        format!("updated at:     {updated_at}"),
    ]
}

/// Single-line preview for `ui-storage list`: control whitespace is escaped and
/// long values are cut to keep a large localStorage from flooding the terminal.
fn ui_storage_value_preview(value: &str) -> String {
    let single_line = value
        .replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    if single_line.chars().count() <= UI_STORAGE_PREVIEW_MAX_CHARS {
        return single_line;
    }
    let mut truncated: String = single_line
        .chars()
        .take(UI_STORAGE_PREVIEW_MAX_CHARS)
        .collect();
    truncated.push_str("...");
    truncated
}

fn format_ui_storage_list(object: &Map<String, Value>) -> Vec<String> {
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() {
        return vec!["(no localStorage keys)".to_string()];
    }
    items
        .iter()
        .filter_map(Value::as_object)
        .map(|item| {
            let key = text(item.get("key"));
            let size = count_text(item.get("sizeBytes"));
            match item.get("value").and_then(Value::as_str) {
                Some(value) => format!("{key}  {size} B  {}", ui_storage_value_preview(value)),
                None => format!("{key}  {size} B"),
            }
        })
        .collect()
}

fn format_ui_storage_item(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("key:            {}", text(object.get("key"))),
        format!("exists:         {}", bool_text(object.get("exists"))),
        format!("size bytes:     {}", count_text(object.get("sizeBytes"))),
    ];
    match object.get("value").and_then(Value::as_str) {
        Some(value) => lines.push(format!("value:          {value}")),
        None => lines.push("value:          (none)".to_string()),
    }
    lines
}

fn format_ui_storage_set_result(object: &Map<String, Value>) -> Vec<String> {
    let previous = match object.get("previousExists").and_then(Value::as_bool) {
        Some(true) => "existed",
        Some(false) => "not set",
        None => "-",
    };
    vec![
        format!("key:            {}", text(object.get("key"))),
        format!("size bytes:     {}", count_text(object.get("sizeBytes"))),
        format!("previous:       {previous}"),
    ]
}

fn format_ui_storage_delete_result(object: &Map<String, Value>) -> Vec<String> {
    vec![
        format!("key:            {}", text(object.get("key"))),
        format!("removed:        {}", bool_text(object.get("removed"))),
    ]
}

fn format_ui_storage_clear_result(object: &Map<String, Value>) -> Vec<String> {
    let count = count_text(object.get("removedCount"));
    let mut lines = vec![format!("removed:        {count} key(s)")];
    for key in object
        .get("removedKeys")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(key) = key.as_str() {
            lines.push(format!("  {key}"));
        }
    }
    lines
}

/// `<at>  <kind>  <target>  <model>  [ok|failed]  <status>  <latency>  <error>`
fn summarize_test_run(object: &Map<String, Value>) -> String {
    let at = object
        .get("at")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let target = object
        .get("targetName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| object.get("targetId").and_then(Value::as_str))
        .unwrap_or("-");
    let model = object
        .get("modelId")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let status = if object.get("success").and_then(Value::as_bool) == Some(true) {
        "ok"
    } else {
        "failed"
    };
    let mut line = format!("{at}  {kind}  {target}  {model}  [{status}]");
    if let Some(code) = object.get("statusCode").and_then(Value::as_u64) {
        line.push_str(&format!("  {code}"));
    }
    if let Some(latency) = object.get("latencyMs").and_then(Value::as_u64) {
        line.push_str(&format!("  {latency}ms"));
    }
    if let Some(error) = object
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        line.push_str(&format!("  {error}"));
    }
    line
}

/// `<modelId>  [ok|failed]  <latency>ms  <error>`
fn summarize_channel_test(object: &Map<String, Value>) -> String {
    let mut line = text(object.get("modelId"));
    line.push_str(if object.get("success").and_then(Value::as_bool) == Some(true) {
        "  [ok]"
    } else {
        "  [failed]"
    });
    if let Some(latency) = object.get("latencyMs").and_then(Value::as_u64) {
        line.push_str(&format!("  {latency}ms"));
    }
    if let Some(error) = object
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        line.push_str(&format!("  {error}"));
    }
    line
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => "-".to_string(),
        Some(other) => other.to_string(),
    }
}

/// `<id>  <name>  source=<type>  tools=<list|->` for `skills list`, with
/// `[disabled]` and `health=<source_health>` suffixes when they carry signal.
fn summarize_managed_skill(object: &Map<String, Value>) -> String {
    let id = text(object.get("id"));
    let name = text(object.get("name"));
    let source_type = text(object.get("source_type"));
    let tools = object
        .get("enabled_tools")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|tool| !tool.trim().is_empty())
                .collect::<Vec<_>>()
                .join(",")
        })
        .filter(|tools| !tools.is_empty())
        .unwrap_or_else(|| "-".to_string());
    let mut line = format!("{id}  {name}  source={source_type}  tools={tools}");
    if object.get("management_enabled").and_then(Value::as_bool) == Some(false) {
        line.push_str("  [disabled]");
    }
    if let Some(health) = object
        .get("source_health")
        .and_then(Value::as_str)
        .filter(|health| !health.is_empty() && *health != "ok")
    {
        line.push_str(&format!("  health={health}"));
    }
    line
}

/// Detailed human form of a single-Skill update result (`skill_id` +
/// `content_changed` + `targets`): one labelled line per summary field plus a
/// `targets:` section with `tool  mode  status  target_path  [error]`.
fn format_skill_update_result(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("skill:          {}", text(object.get("skill_id"))),
        format!("name:           {}", text(object.get("name"))),
        format!("hash:           {}", text(object.get("content_hash"))),
    ];
    if let Some(revision) = object
        .get("source_revision")
        .and_then(Value::as_str)
        .filter(|revision| !revision.trim().is_empty())
    {
        lines.push(format!("revision:       {revision}"));
    }
    lines.push(format!(
        "changed:        {}",
        bool_text(object.get("content_changed"))
    ));
    lines.push("targets:".to_string());
    let targets = object
        .get("targets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if targets.is_empty() {
        lines.push("  (none)".to_string());
    }
    for target in targets {
        let Some(target) = target.as_object() else {
            lines.push(format!("  {target}"));
            continue;
        };
        let mut line = format!(
            "  {}  {}  {}  {}",
            text(target.get("tool")),
            text(target.get("mode")),
            text(target.get("status")),
            text(target.get("target_path"))
        );
        if let Some(error) = target
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            line.push_str(&format!("  {error}"));
        }
        lines.push(line);
    }
    lines
}

fn mcp_tools_text(value: Option<&Value>) -> String {
    let tools = value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|tool| !tool.trim().is_empty())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    if tools.is_empty() {
        "-".to_string()
    } else {
        tools
    }
}

/// `<id>  <name>  type=<type>  tools=<list|->` for `mcp list`, with
/// `[disabled]` and `errors=<n>` suffixes when they carry signal.
fn summarize_mcp_server(object: &Map<String, Value>) -> String {
    let mut line = format!(
        "{}  {}  type={}  tools={}",
        text(object.get("id")),
        text(object.get("name")),
        text(object.get("server_type")),
        mcp_tools_text(object.get("enabled_tools"))
    );
    if object.get("management_enabled").and_then(Value::as_bool) == Some(false) {
        line.push_str("  [disabled]");
    }
    let error_count = object
        .get("sync_details")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| item.get("status").and_then(Value::as_str) == Some("error"))
                .count()
        })
        .unwrap_or(0);
    if error_count > 0 {
        line.push_str(&format!("  errors={error_count}"));
    }
    line
}

/// `<key>  <display_name>  [installed|not-installed]  <mcp_config_path|->`
/// for `mcp tools`.
fn summarize_runtime_tool(object: &Map<String, Value>) -> String {
    let installed = if object.get("installed").and_then(Value::as_bool) == Some(true) {
        "installed"
    } else {
        "not-installed"
    };
    let config_path = object
        .get("mcp_config_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .unwrap_or("-");
    format!(
        "{}  {}  [{installed}]  {config_path}",
        text(object.get("key")),
        text(object.get("display_name"))
    )
}

/// `<server_name?>  <tool>  <ok|error>  <error_message?>` for one sync result.
fn summarize_mcp_sync_result_item(object: &Map<String, Value>) -> String {
    let mut line = String::new();
    if let Some(server_name) = object
        .get("server_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        line.push_str(server_name);
        line.push_str("  ");
    }
    let status = if object.get("success").and_then(Value::as_bool) == Some(true) {
        "ok"
    } else {
        "error"
    };
    line.push_str(&format!("{}  {status}", text(object.get("tool"))));
    if let Some(message) = object
        .get("error_message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        line.push_str("  ");
        line.push_str(message);
    }
    line
}

/// Full human view of one MCP server DTO (`mcp get/create/update/enable-tool/
/// disable-tool/disable`). `server_config` is intentionally never printed.
fn format_mcp_server_detail(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!("id:             {}", text(object.get("id"))),
        format!("name:           {}", text(object.get("name"))),
        format!("type:           {}", text(object.get("server_type"))),
        format!(
            "enabled:        {}",
            bool_text(object.get("management_enabled"))
        ),
        format!(
            "tools:          {}",
            mcp_tools_text(object.get("enabled_tools"))
        ),
    ];
    if let Some(timeout) = object.get("timeout").filter(|value| !value.is_null()) {
        lines.push(format!("timeout:        {}", text(Some(timeout))));
    }
    lines.push("sync:".to_string());
    let sync_details = object
        .get("sync_details")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if sync_details.is_empty() {
        lines.push("  (none)".to_string());
    }
    for detail in sync_details {
        let Some(detail) = detail.as_object() else {
            lines.push(format!("  {detail}"));
            continue;
        };
        let mut line = format!(
            "  {}  {}",
            text(detail.get("tool")),
            text(detail.get("status"))
        );
        if let Some(message) = detail
            .get("error_message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
        {
            line.push_str("  ");
            line.push_str(message);
        }
        lines.push(line);
    }
    lines
}

fn format_mcp_sync_lines(results: &[Value]) -> Vec<String> {
    if results.is_empty() {
        return vec!["  (none)".to_string()];
    }
    results
        .iter()
        .map(|result| match result.as_object() {
            Some(object) => format!("  {}", summarize_mcp_sync_result_item(object)),
            None => format!("  {result}"),
        })
        .collect()
}

/// `mcp sync` response: optional `tool:` line plus per-result lines.
fn format_mcp_sync_response(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(tool) = object.get("tool").and_then(Value::as_str) {
        lines.push(format!("tool:           {tool}"));
    }
    lines.push("results:".to_string());
    let results = object
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.extend(format_mcp_sync_lines(results));
    lines
}

/// `mcp enable` response: server detail, `previous tools` and restore sync results.
fn format_mcp_enable_result(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = match object.get("server").and_then(Value::as_object) {
        Some(server) => format_mcp_server_detail(server),
        None => vec![format!("server:         {}", text(object.get("server")))],
    };
    lines.push(format!(
        "previous tools: {}",
        mcp_tools_text(object.get("previousTools"))
    ));
    lines.push("sync results:".to_string());
    let sync_results = object
        .get("syncResults")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    lines.extend(format_mcp_sync_lines(sync_results));
    lines
}

/// `mcp scan` response: summary counts plus discovered server rows.
fn format_mcp_scan_result(object: &Map<String, Value>) -> Vec<String> {
    let mut lines = vec![
        format!(
            "tools scanned:  {}",
            count_text(object.get("total_tools_scanned"))
        ),
        format!(
            "servers found:  {}",
            count_text(object.get("total_servers_found"))
        ),
    ];
    let servers = object
        .get("servers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if servers.is_empty() {
        lines.push("servers:        (none)".to_string());
    } else {
        lines.push("servers:".to_string());
        for server in servers {
            let Some(server) = server.as_object() else {
                lines.push(format!("  {server}"));
                continue;
            };
            lines.push(format!(
                "  {}  {}  type={}",
                text(server.get("tool_key")),
                text(server.get("name")),
                text(server.get("server_type"))
            ));
        }
    }
    lines
}

/// `mcp import` response: imported / skipped counts, duplicated names and errors.
fn format_mcp_import_result(object: &Map<String, Value>) -> Vec<String> {
    let duplicated = string_list(object.get("servers_duplicated")).join(", ");
    let errors = string_list(object.get("errors")).join("; ");
    let or_dash = |text: String| {
        if text.is_empty() {
            "-".to_string()
        } else {
            text
        }
    };
    vec![
        format!(
            "imported:       {}",
            count_text(object.get("servers_imported"))
        ),
        format!(
            "skipped:        {}",
            count_text(object.get("servers_skipped"))
        ),
        format!("duplicated:     {}", or_dash(duplicated)),
        format!("errors:         {}", or_dash(errors)),
    ]
}

fn bool_text(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_bool) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{PersonaApplyTarget, PersonaImportKind};
    use clap::Parser;

    fn settings_fields() -> PluginSettingsFields {
        PluginSettingsFields {
            bun_path: None,
            clear_bun_path: false,
            node_path: None,
            clear_node_path: false,
            npm_registry: None,
            china_mirror: None,
            follow_app_proxy: None,
            auto_update: None,
            auto_update_interval: None,
            reader_max_file_mb: None,
            reader_job_timeout_secs: None,
            reader_idle_timeout_secs: None,
            host_idle_sleep: None,
            host_idle_sleep_minutes: None,
            json_body: None,
        }
    }

    #[test]
    fn pricing_summary_shows_context_tier_thresholds_compactly() {
        let value = json!({
            "model_id": "gpt-6.3-astra",
            "display_name": "GPT-6.3 Astra",
            "input_cost_per_million": "8",
            "output_cost_per_million": "40",
            "cache_read_cost_per_million": "0.40",
            "cache_creation_cost_per_million": "10",
            "context_tiers": [{"over_tokens": 272000}]
        });
        let line = summarize_model_pricing(value.as_object().unwrap());
        assert!(line.contains("tiers: >272K"), "{line}");

        let value = json!({
            "model_id": "plain",
            "display_name": "Plain",
            "input_cost_per_million": "1",
            "output_cost_per_million": "2",
            "cache_read_cost_per_million": "0",
            "cache_creation_cost_per_million": "0",
            "context_tiers": []
        });
        let line = summarize_model_pricing(value.as_object().unwrap());
        assert!(!line.contains("tiers:"), "{line}");
    }

    #[test]
    fn context_tier_threshold_formats_millions_and_kilobytes() {
        assert_eq!(format_context_tier_threshold(1_000_000), ">1M");
        assert_eq!(format_context_tier_threshold(1_050_000), ">1.05M");
        assert_eq!(format_context_tier_threshold(1_500_000), ">1.5M");
        assert_eq!(format_context_tier_threshold(2_000_000), ">2M");
        assert_eq!(format_context_tier_threshold(272_000), ">272K");
        assert_eq!(format_context_tier_threshold(2_005_000), ">2005K");
        assert_eq!(format_context_tier_threshold(123_456), ">123456");
        assert_eq!(format_context_tier_threshold(0), ">0");
    }

    #[test]
    fn dedupe_diagnose_path_carries_the_optional_cli_filter() {
        assert_eq!(
            dedupe_diagnose_path(None, 20),
            "/v1/gateway/dedupe-diagnose?limit=20"
        );
        assert_eq!(
            dedupe_diagnose_path(Some("agent:alpha"), 5),
            "/v1/gateway/dedupe-diagnose?limit=5&cliKey=agent%3Aalpha"
        );
    }

    #[test]
    fn dedupe_report_lists_counts_outcomes_and_nearby_candidates() {
        let report = json!({
            "totalInspected": 2,
            "matchedCount": 1,
            "unmatchedCount": 1,
            "windowStartGraceSecs": 10,
            "windowEndGraceSecs": 30,
            "items": [
                {
                    "requestId": "SESSION:msg-1",
                    "appType": "claude",
                    "model": "claude-x",
                    "createdAt": 1000,
                    "outcome": "matched_envelope_exact",
                    "matchedProxyId": "SESSION:msg-1",
                    "nearbyCandidates": []
                },
                {
                    "requestId": "SESSION:claude:sess-2",
                    "appType": "claude",
                    "model": "claude-x",
                    "createdAt": 2000,
                    "outcome": "unmatched",
                    "unmatchedReason": "proxy_mismatch",
                    "nearbyCandidates": [{
                        "proxyRequestId": "gw-1",
                        "statusCode": 200,
                        "timeDeltaSecs": 4,
                        "mismatchReasons": ["token_mismatch", "already_claimed"]
                    }]
                }
            ]
        });
        let lines = format_dedupe_report(report.as_object().unwrap());
        assert_eq!(lines[0], "inspected:      2");
        assert_eq!(lines[1], "matched:        1");
        assert_eq!(lines[2], "unmatched:      1");
        assert_eq!(lines[3], "grace window:   -10s / +30s");
        assert!(lines.iter().any(|line| line.contains("matched_envelope_exact")
            && line.contains("SESSION:msg-1")), "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("(proxy_mismatch)")), "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("candidate gw-1")
            && line.contains("dt=+4s")
            && line.contains("token_mismatch,already_claimed")), "{lines:?}");

        let empty = json!({
            "totalInspected": 0, "matchedCount": 0, "unmatchedCount": 0,
            "windowStartGraceSecs": 10, "windowEndGraceSecs": 30, "items": []
        });
        let lines = format_dedupe_report(empty.as_object().unwrap());
        assert!(lines.last().unwrap().contains("no session rows"), "{lines:?}");
    }

    #[test]
    fn settings_patch_is_empty_without_edit_flags() {
        let patch = settings_patch(&settings_fields()).unwrap();
        assert!(patch.as_object().unwrap().is_empty());
    }

    #[test]
    fn settings_request_body_reads_only_when_no_source_is_given() {
        assert_eq!(settings_request_body(&None).unwrap(), None);

        // A missing or malformed source is a usage error (exit 2), never a
        // silent read.
        let missing = Some("aitoolbox-missing-settings-patch.json".to_string());
        let error = settings_request_body(&missing).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn settings_patch_translates_the_china_mirror_switch() {
        let fields = PluginSettingsFields {
            china_mirror: Some(true),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["npmRegistry"], NPM_REGISTRY_CHINA);

        let fields = PluginSettingsFields {
            china_mirror: Some(false),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["npmRegistry"], NPM_REGISTRY_OFFICIAL);
    }

    #[test]
    fn settings_patch_clears_the_bun_path() {
        let fields = PluginSettingsFields {
            clear_bun_path: true,
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["bunManualPath"], "");
    }

    #[test]
    fn settings_patch_maps_auto_update_fields() {
        let fields = PluginSettingsFields {
            auto_update: Some(true),
            auto_update_interval: Some(6),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["autoUpdateEnabled"], true);
        assert_eq!(patch["autoUpdateIntervalHours"], 6);
    }

    #[test]
    fn settings_human_output_marks_zero_reader_limits_as_unlimited() {
        let settings = json!({
            "bunManualPath": "",
            "readerRuntimes": { "node": "" },
            "npmRegistry": "https://registry.npmjs.org",
            "followAppProxy": true,
            "providerAutoCheckin": {},
            "autoUpdateEnabled": false,
            "autoUpdateIntervalHours": 24,
            "lastAutoUpdateCheckAt": null,
            "readerMaxFileSizeMb": 0,
            "readerJobTimeoutSecs": 0,
            "readerIdleTimeoutSecs": 60
        });
        let lines = format_plugin_settings(settings.as_object().unwrap());
        assert!(lines.contains(&"bun path:       auto".to_string()), "{lines:?}");
        assert!(lines.contains(&"node path:      auto".to_string()), "{lines:?}");
        assert!(lines.contains(&"reader file:    unlimited".to_string()), "{lines:?}");
        assert!(lines.contains(&"reader job:     unlimited".to_string()), "{lines:?}");
        assert!(lines.contains(&"reader idle:    60 s".to_string()), "{lines:?}");

        let bounded = json!({
            "readerMaxFileSizeMb": 256,
            "readerJobTimeoutSecs": 1800,
            "readerIdleTimeoutSecs": 60
        });
        let lines = format_plugin_settings(bounded.as_object().unwrap());
        assert!(lines.contains(&"reader file:    256 MiB".to_string()), "{lines:?}");
        assert!(lines.contains(&"reader job:     1800 s".to_string()), "{lines:?}");
    }

    #[test]
    fn settings_patch_maps_reader_limits() {
        let fields = PluginSettingsFields {
            reader_max_file_mb: Some(0),
            reader_job_timeout_secs: Some(3600),
            reader_idle_timeout_secs: Some(30),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["readerMaxFileSizeMb"], 0);
        assert_eq!(patch["readerJobTimeoutSecs"], 3600);
        assert_eq!(patch["readerIdleTimeoutSecs"], 30);
    }

    #[test]
    fn settings_patch_maps_host_idle_sleep_fields() {
        let fields = PluginSettingsFields {
            host_idle_sleep: Some(true),
            host_idle_sleep_minutes: Some(15),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["hostIdleSleepEnabled"], true);
        assert_eq!(patch["hostIdleSleepMinutes"], 15);

        let fields = PluginSettingsFields {
            host_idle_sleep: Some(false),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["hostIdleSleepEnabled"], false);
        assert!(patch.get("hostIdleSleepMinutes").is_none());
    }

    #[test]
    fn settings_human_output_shows_host_idle_sleep() {
        let off = json!({
            "hostIdleSleepEnabled": false,
            "hostIdleSleepMinutes": 10
        });
        let lines = format_plugin_settings(off.as_object().unwrap());
        assert!(
            lines.contains(&"host idle:      off (10 min)".to_string()),
            "{lines:?}"
        );

        let on = json!({
            "hostIdleSleepEnabled": true,
            "hostIdleSleepMinutes": 30
        });
        let lines = format_plugin_settings(on.as_object().unwrap());
        assert!(
            lines.contains(&"host idle:      on (30 min)".to_string()),
            "{lines:?}"
        );
    }

    #[test]
    fn settings_patch_maps_reader_node_path() {
        let fields = PluginSettingsFields {
            node_path: Some("/opt/node".to_string()),
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["readerRuntimes"], json!({"node": "/opt/node"}));

        let fields = PluginSettingsFields {
            clear_node_path: true,
            ..settings_fields()
        };
        let patch = settings_patch(&fields).unwrap();
        assert_eq!(patch["readerRuntimes"], json!({"node": null}));
    }

    #[test]
    fn reader_helpers_build_payloads() {
        assert_eq!(
            reader_probe_body("demo", "reader-a", None, None, None),
            json!({"pluginId": "demo", "readerId": "reader-a"})
        );
        assert_eq!(
            reader_probe_body(
                "demo",
                "reader-a",
                Some("qodercli"),
                Some("transcript"),
                Some(5),
            ),
            json!({
                "pluginId": "demo",
                "readerId": "reader-a",
                "toolKey": "qodercli",
                "sourceKind": "transcript",
                "limit": 5,
            })
        );

        assert_eq!(
            reader_runtime_probe_body("node", None),
            json!({"runtime": "node"})
        );
        assert_eq!(
            reader_runtime_probe_body("bun", Some("/opt/bun/bin/bun")),
            json!({"runtime": "bun", "path": "/opt/bun/bin/bun"})
        );
    }

    #[test]
    fn runtime_probe_output_shows_the_resolved_executable_or_the_error() {
        let success = json!({
            "ok": true,
            "version": "v22.11.0",
            "resolvedPath": "/usr/bin/node",
            "source": "system",
            "error": null,
        });
        let lines = format_reader_runtime_probe(success.as_object().unwrap());
        assert_eq!(
            lines,
            vec![
                "status:         OK",
                "version:        v22.11.0",
                "source:         system",
                "resolved path:  /usr/bin/node",
            ]
        );

        let failure = json!({
            "ok": false,
            "version": null,
            "resolvedPath": null,
            "source": null,
            "error": "'/opt/missing' does not exist",
        });
        let lines = format_reader_runtime_probe(failure.as_object().unwrap());
        assert_eq!(
            lines,
            vec![
                "status:         FAILED",
                "error:          '/opt/missing' does not exist",
            ]
        );
    }

    #[test]
    fn reader_probe_gets_a_longer_socket_timeout() {
        let probe = ReaderCommand::Probe {
            plugin_id: "demo".to_string(),
            reader_id: "reader-a".to_string(),
            tool: None,
            source_kind: None,
            limit: None,
        };
        assert_eq!(reader_command_timeout(&probe, 120), 300);
        assert_eq!(reader_command_timeout(&ReaderCommand::List, 120), 120);
    }

    #[test]
    fn reorder_output_keeps_json_and_ranks_the_human_listing() {
        let records = json!([
            {"id": "second", "displayName": "Second"},
            {"id": "first", "displayName": "First"},
        ]);
        // `--json` must be the server response verbatim.
        assert_eq!(reorder_output(true, records.clone()), records);
        assert_eq!(
            reorder_output(false, records),
            json!({
                "order": [
                    {"id": "second", "displayName": "Second"},
                    {"id": "first", "displayName": "First"},
                ]
            })
        );
        assert_eq!(
            reorder_line(0, &json!({"id": "second", "displayName": "Second"})),
            "#1 second  Second"
        );
        assert_eq!(
            reorder_line(1, &json!({"id": "first", "displayName": "First"})),
            "#2 first  First"
        );
    }

    #[test]
    fn plugin_update_gets_a_longer_socket_timeout() {
        let base = 120;
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Update {
                    id: Some("demo".to_string()),
                    check_only: false,
                },
                base,
            ),
            600
        );
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Update {
                    id: None,
                    check_only: false,
                },
                base,
            ),
            1800
        );
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Update {
                    id: Some("demo".to_string()),
                    check_only: true,
                },
                base,
            ),
            120
        );
        assert_eq!(plugin_command_timeout(&PluginCommand::List, base), 120);
    }

    #[test]
    fn plugin_checkin_plan_run_gets_a_longer_socket_timeout() {
        let base = 120;
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanRun {
                        id: "plan-1".to_string(),
                    },
                },
                base,
            ),
            330
        );
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Checkin {
                    command: PluginCheckinCommand::Status,
                },
                base,
            ),
            base
        );
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::AccountCheckin {
                    provider: "demo".to_string(),
                    account: None,
                    proxy: None,
                },
                base,
            ),
            330
        );
    }

    #[test]
    fn checkin_plan_upsert_body_defaults_providers_and_respects_flags() {
        let body = checkin_plan_upsert_body(None, None, None, &[], None, None).unwrap();
        assert_eq!(body["name"], "");
        assert_eq!(body["startTime"], "07:00");
        assert_eq!(body["endTime"], "07:30");
        assert_eq!(body["providers"], json!([]));
        assert!(body.get("enabled").is_none());

        let body = checkin_plan_upsert_body(
            Some("Morning"),
            Some("07:10"),
            Some("07:40"),
            &["alpha=08:00".to_string(), "beta".to_string()],
            Some(false),
            None,
        )
        .unwrap();
        assert_eq!(body["name"], "Morning");
        assert_eq!(body["startTime"], "07:10");
        assert_eq!(body["endTime"], "07:40");
        assert_eq!(body["enabled"], false);
        assert_eq!(
            body["providers"],
            json!([
                { "providerId": "alpha", "customStartTime": "08:00" },
                { "providerId": "beta" }
            ])
        );

        for specs in [
            vec!["".to_string()],
            vec!["=08:00".to_string()],
            vec!["alpha=".to_string()],
            vec!["alpha=8:00".to_string()],
            vec!["alpha=24:00".to_string()],
            vec!["alpha=08:60".to_string()],
            vec!["alpha=08:00=09:00".to_string()],
        ] {
            let error =
                checkin_plan_upsert_body(None, None, None, &specs, None, None).unwrap_err();
            assert!(matches!(error, Failure::Usage(_)), "{specs:?}");
        }
    }

    #[test]
    fn checkin_json_body_flags_load_full_objects() {
        let plan_path = std::env::temp_dir().join("aitoolbox-checkin-plan-test.json");
        std::fs::write(
            &plan_path,
            r#"{"id":"plan-1","name":"Morning","providers":[{"providerId":"alpha"}]}"#,
        )
        .unwrap();
        let body = checkin_plan_upsert_body(
            None,
            None,
            None,
            &[],
            None,
            Some(plan_path.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(body["id"], "plan-1");
        assert_eq!(body["name"], "Morning");
        assert_eq!(body["providers"][0]["providerId"], "alpha");
        std::fs::remove_file(&plan_path).ok();

        let retry_path = std::env::temp_dir().join("aitoolbox-checkin-retry-test.json");
        std::fs::write(&retry_path, r#"{"maxRetriesPerDay":4}"#).unwrap();
        let body = checkin_retry_body(
            None,
            None,
            None,
            None,
            &[],
            false,
            Some(retry_path.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(body, json!({ "maxRetriesPerDay": 4 }));
        std::fs::remove_file(&retry_path).ok();

        let bad_path = std::env::temp_dir().join("aitoolbox-checkin-bad-test.json");
        std::fs::write(&bad_path, "[]").unwrap();
        assert!(matches!(
            checkin_plan_upsert_body(
                None,
                None,
                None,
                &[],
                None,
                Some(bad_path.to_str().unwrap()),
            ),
            Err(Failure::Usage(_))
        ));
        std::fs::write(&bad_path, "not json").unwrap();
        assert!(matches!(
            checkin_retry_body(
                None,
                None,
                None,
                None,
                &[],
                false,
                Some(bad_path.to_str().unwrap()),
            ),
            Err(Failure::Usage(_))
        ));
        std::fs::remove_file(&bad_path).ok();
    }

    #[test]
    fn checkin_retry_body_builds_partial_patch_and_clear() {
        let body = checkin_retry_body(
            Some(true),
            Some(45),
            Some(5),
            Some(false),
            &["12:00".to_string(), "20:00".to_string()],
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "autoRetryEnabled": true,
                "retryDelayMinutes": 45,
                "maxRetriesPerDay": 5,
                "fixedRetryEnabled": false,
                "fixedRetryTimes": ["12:00", "20:00"],
            })
        );

        let body = checkin_retry_body(None, None, None, None, &[], true, None).unwrap();
        assert_eq!(body, json!({ "fixedRetryTimes": [] }));

        let body = checkin_retry_body(None, Some(30), None, None, &[], false, None).unwrap();
        assert_eq!(body, json!({ "retryDelayMinutes": 30 }));

        assert!(matches!(
            checkin_retry_body(None, None, None, None, &[], false, None),
            Err(Failure::Usage(_))
        ));
    }

    #[test]
    fn checkin_runs_path_encodes_only_provided_filters() {
        assert_eq!(
            checkin_runs_path(None, None, None, None, None, None),
            "/v1/plugins/checkin/runs"
        );
        assert_eq!(
            checkin_runs_path(
                Some("7d"),
                Some("demo"),
                Some("retry"),
                Some("action_required"),
                Some("primary account"),
                Some(50),
            ),
            "/v1/plugins/checkin/runs?range=7d&provider=demo&source=retry&outcome=action_required&search=primary%20account&limit=50"
        );
    }

    #[test]
    fn checkin_snapshot_and_config_render_plans_progress_and_retry_rules() {
        let snapshot = json!({
            "beijingDay": "2026-12-20",
            "serverTime": "2026-12-20T07:05:00+08:00",
            "nextRunAt": "2026-12-20T07:10:00+08:00",
            "todayTotalAccounts": 3,
            "todayCompletedAccounts": 2,
            "todayFailedAccounts": 1,
            "config": {
                "enabled": true,
                "randomSeed": "seed",
                "updatedAt": "2026-12-20T00:00:00+08:00",
                "plans": [],
                "retry": {
                    "autoRetryEnabled": true,
                    "retryDelayMinutes": 30,
                    "maxRetriesPerDay": 3,
                    "fixedRetryEnabled": true,
                    "fixedRetryTimes": ["12:00", "20:00"]
                }
            },
            "plans": [{
                "plan": {
                    "id": "plan-1",
                    "name": "Morning",
                    "enabled": true,
                    "startTime": "07:00",
                    "endTime": "07:30",
                    "providers": [
                        { "providerId": "alpha", "customStartTime": "08:00" },
                        { "providerId": "beta", "customStartTime": null }
                    ],
                    "lastRunAt": null
                },
                "totalAccounts": 3,
                "completedAccounts": 2,
                "failedAccounts": 1,
                "windows": [],
                "slots": []
            }]
        });
        let lines = format_checkin_snapshot(snapshot.as_object().unwrap());
        assert_eq!(lines[0], "beijing day:    2026-12-20");
        assert!(lines.iter().any(|line| line == "schedule:       enabled"), "{lines:?}");
        assert!(lines.iter().any(|line| line == "next run:       2026-12-20T07:10:00+08:00"), "{lines:?}");
        assert!(lines.iter().any(|line| line == "today:          2/3 completed, 1 failed"), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains(
                "Morning  plan-1  [enabled]  07:00-07:30  providers=alpha@08:00, beta"
            ) && line.contains("2/3 completed, 1 failed")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line == "auto retry:     yes (every 30m, max 3/day)"), "{lines:?}");
        assert!(lines.iter().any(|line| line == "fixed retry:    yes (12:00, 20:00)"), "{lines:?}");

        let config = json!({
            "enabled": false,
            "randomSeed": "seed",
            "updatedAt": "2026-12-20T00:00:00+08:00",
            "plans": [{
                "id": "plan-1",
                "name": "Morning",
                "enabled": true,
                "startTime": "07:00",
                "endTime": "07:30",
                "providers": [],
                "lastRunAt": "2026-12-19T07:10:00+08:00"
            }],
            "retry": {
                "autoRetryEnabled": false,
                "retryDelayMinutes": 30,
                "maxRetriesPerDay": 3,
                "fixedRetryEnabled": false,
                "fixedRetryTimes": []
            }
        });
        let lines = format_checkin_config(config.as_object().unwrap());
        assert_eq!(lines[0], "schedule:       disabled");
        assert!(
            lines.iter().any(|line| line.contains(
                "Morning  plan-1  [enabled]  07:00-07:30  providers=(none)  last_run=2026-12-19T07:10:00+08:00"
            )),
            "{lines:?}"
        );
        assert!(lines.iter().any(|line| line == "auto retry:     no"), "{lines:?}");
        assert!(lines.iter().any(|line| line == "fixed retry:    no"), "{lines:?}");
    }

    #[test]
    fn checkin_provider_summaries_show_notify_mode_and_targets() {
        let mut plan = json!({
            "id": "plan-1",
            "name": "Morning",
            "enabled": true,
            "startTime": "07:00",
            "endTime": "07:30",
            "providers": [
                { "providerId": "alpha", "customStartTime": "08:00", "notifyMode": "on_failure", "notifyChannelIds": ["ch-a", "ch-b"] },
                { "providerId": "beta", "notifyMode": "always", "notifyChannelIds": [] },
                { "providerId": "gamma", "notifyMode": "off", "notifyChannelIds": ["ignored"] },
                { "providerId": "delta" }
            ]
        });
        assert_eq!(
            checkin_provider_list(plan.as_object().unwrap()),
            "alpha@08:00[notify=on_failure: ch-a,ch-b], beta[notify=always: all], gamma, delta"
        );

        // The snapshot and saved-plan formatters share the provider summary.
        let lines = format_checkin_plan(plan.as_object().unwrap());
        assert_eq!(
            lines[3],
            "providers:      alpha@08:00[notify=on_failure: ch-a,ch-b], beta[notify=always: all], gamma, delta"
        );

        let snapshot = json!({
            "beijingDay": "2026-12-20",
            "config": { "enabled": true, "retry": { "autoRetryEnabled": false, "retryDelayMinutes": 30, "maxRetriesPerDay": 3, "fixedRetryEnabled": false, "fixedRetryTimes": [] } },
            "plans": [{
                "plan": {
                    "id": "plan-1",
                    "name": "Morning",
                    "enabled": true,
                    "startTime": "07:00",
                    "endTime": "07:30",
                    "providers": [
                        { "providerId": "alpha", "notifyMode": "on_failure", "notifyChannelIds": ["ch-a"] },
                        { "providerId": "beta", "notifyMode": "always", "notifyChannelIds": [] }
                    ],
                    "lastRunAt": null
                },
                "totalAccounts": 1,
                "completedAccounts": 0,
                "failedAccounts": 1,
                "windows": [],
                "slots": []
            }]
        });
        let lines = format_checkin_snapshot(snapshot.as_object().unwrap());
        assert!(
            lines.iter().any(|line| line.contains(
                "Morning  plan-1  [enabled]  07:00-07:30  providers=alpha[notify=on_failure: ch-a], beta[notify=always: all]"
            )),
            "{lines:?}"
        );

        // Missing notify fields on older payloads keep the plain summary.
        plan = json!({ "providers": [{ "providerId": "alpha", "customStartTime": null }] });
        assert_eq!(checkin_provider_list(plan.as_object().unwrap()), "alpha");
    }

    #[test]
    fn checkin_plan_run_and_runs_history_render_outcomes() {
        let plan = json!({
            "id": "plan-1",
            "name": "Morning",
            "enabled": false,
            "startTime": "07:00",
            "endTime": "07:30",
            "providers": [{ "providerId": "alpha", "customStartTime": null }],
            "lastRunAt": null
        });
        let lines = format_checkin_plan(plan.as_object().unwrap());
        assert_eq!(lines[0], "plan:           Morning  plan-1");
        assert_eq!(lines[1], "status:         disabled");
        assert_eq!(lines[2], "window:         07:00-07:30");
        assert_eq!(lines[3], "providers:      alpha");

        let record = json!({
            "id": "run-1",
            "timestamp": "2026-12-20T07:05:00+08:00",
            "beijingDay": "2026-12-20",
            "providerId": "alpha",
            "providerName": "Alpha Channel",
            "accountKey": "primary",
            "accountDisplayName": "Primary Account",
            "source": "scheduled",
            "planId": "plan-1",
            "planName": "Morning",
            "windowLabel": "07:00-07:30",
            "outcome": "action_required",
            "message": "Open the vendor page to finish verification"
        });
        let run = json!({
            "planId": "plan-1",
            "total": 1,
            "succeeded": 0,
            "failed": 0,
            "skipped": 1,
            "results": [record]
        });
        let lines = format_checkin_plan_run(run.as_object().unwrap());
        assert_eq!(lines[0], "plan:           plan-1");
        assert_eq!(
            lines[1],
            "total:          1 (succeeded 0, failed 0, skipped 1)"
        );
        assert!(
            lines[2].contains(
                "Alpha Channel / Primary Account  scheduled  action_required  plan=Morning  Open the vendor page to finish verification"
            ),
            "{lines:?}"
        );

        let runs = json!({ "items": [record], "total": 4 });
        let lines = format_checkin_runs(runs.as_object().unwrap());
        assert_eq!(lines[0], "total:          4 (showing 1)");
        assert!(
            lines[1].starts_with(
                "2026-12-20T07:05:00+08:00  Alpha Channel / Primary Account  scheduled  action_required"
            ),
            "{lines:?}"
        );

        let empty = json!({ "items": [], "total": 0 });
        assert_eq!(
            format_checkin_runs(empty.as_object().unwrap()),
            vec![
                "total:          0 (showing 0)".to_string(),
                "(none)".to_string()
            ]
        );
    }

    #[test]
    fn summarize_item_shows_test_run_traces() {
        assert_eq!(
            summarize_item(&json!({
                "at": "2026-12-05T21:40:12+08:00",
                "kind": "custom-channel",
                "targetId": "custom-demo",
                "targetName": "Demo",
                "modelId": "gpt-5",
                "success": false,
                "statusCode": 429,
                "latencyMs": 812,
                "error": "rate limited",
                "request": {"method": "POST", "url": "https://example.test"},
                "response": {"statusCode": 429},
            })),
            "2026-12-05T21:40:12+08:00  custom-channel  Demo  gpt-5  [failed]  429  812ms  rate limited"
        );
    }

    #[test]
    fn summarize_item_shows_update_versions_and_status() {
        let item = json!({
            "pluginId": "demo",
            "displayName": "Demo",
            "currentVersion": "1.0.0",
            "latestVersion": "1.1.0",
            "status": "available",
            "message": "",
        });
        assert_eq!(
            summarize_item(&item),
            "demo  Demo  v1.0.0 -> v1.1.0  [available]"
        );
    }

    #[test]
    fn summarize_item_shows_plugin_provider_tags() {
        assert_eq!(
            summarize_item(&json!({
                "id": "plugin-a",
                "spec": "demo-plugin",
                "name": "Plugin A",
                "models": [],
                "signedIn": true,
                "tags": ["vip", " fast ", ""],
            })),
            "plugin-a  Plugin A  tags=vip,fast"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "plugin-a",
                "spec": "demo-plugin",
                "name": "Plugin A",
                "models": [],
                "signedIn": true,
                "tags": [],
            })),
            "plugin-a  Plugin A"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "plugin-a",
                "spec": "demo-plugin",
                "name": "Plugin A",
                "models": [],
                "signedIn": true,
                "tags": ["  ", ""],
            })),
            "plugin-a  Plugin A"
        );
    }

    #[test]
    fn summarize_item_shows_plugin_tools_actions_panels_and_hooks() {
        assert_eq!(
            summarize_item(&json!({
                "mcpName": "demo_forecast",
                "pluginName": "Demo",
                "description": "Forecast the weather",
            })),
            "demo_forecast  [Demo]  Forecast the weather"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "open-dashboard",
                "menu": "provider",
                "title": "Open dashboard",
                "pluginName": "Demo",
            })),
            "Demo  provider/open-dashboard  Open dashboard"
        );
        assert_eq!(
            summarize_item(&json!({
                "panelId": "provider-status",
                "slot": "provider",
                "title": "Status",
                "pluginName": "Demo",
            })),
            "Demo  provider/provider-status  Status"
        );
        assert_eq!(
            summarize_item(&json!({
                "pluginName": "Demo",
                "calls": 12,
                "failures": 1,
                "avgMillis": 3.0,
                "lastOutcome": "ready",
            })),
            "Demo  calls=12 failures=1 avg=3.0ms last=ready"
        );
    }

    #[test]
    fn summarize_item_shows_reader_records_and_probe_reports() {
        assert_eq!(
            summarize_item(&json!({
                "pluginId": "demo",
                "pluginName": "Demo",
                "readerId": "qoder-transcripts",
                "runtime": "node",
                "entry": "worker.js",
                "runtimeAvailable": true,
            })),
            "demo/qoder-transcripts  runtime=node  [ready]  [plugin enabled]  targets=none  worker.js"
        );
        assert_eq!(
            summarize_item(&json!({
                "pluginId": "demo",
                "readerId": "qoder-transcripts",
                "runtime": "node",
                "entry": "worker.js",
                "runtimeAvailable": false,
            })),
            "demo/qoder-transcripts  runtime=node  [missing]  [plugin enabled]  targets=none  worker.js"
        );
        assert_eq!(
            summarize_item(&json!({
                "pluginId": "demo",
                "readerId": "qoder-transcripts",
                "runtime": "node",
                "entry": "worker.js",
                "runtimeAvailable": true,
                "pluginEnabled": false,
                "activeTargets": [
                    {"toolKey": "qodercli", "sourceKind": "transcript", "status": "active"},
                    {
                        "toolKey": "claude",
                        "sourceKind": "transcript",
                        "status": "shadowed",
                        "shadowedByPluginId": "other",
                    },
                    {"toolKey": "gemini", "sourceKind": "transcript", "status": "unsupported"},
                ],
            })),
            "demo/qoder-transcripts  runtime=node  [ready]  [plugin disabled]  \
             targets=active:qodercli/transcript,shadowed:claude/transcript->other,\
             unsupported:gemini/transcript  worker.js"
        );

        let probe = json!({
            "ok": false,
            "stage": "discover",
            "errorCode": "permission_denied",
            "errorMessage": "denied",
            "durationMs": 42,
            "protocolVersion": 1,
            "capabilities": ["discover", "read"],
            "runtimePath": "/usr/bin/node",
            "rootPaths": ["/home/u/.qoder/projects"],
            "discoveredCount": 12,
            "sampleEntries": [
                {"rootId": "root-0", "relPath": "a/b.jsonl", "size": 2048},
            ],
        });
        let lines = format_reader_probe(probe.as_object().unwrap());
        assert!(lines.iter().any(|line| line == "ok:             no"));
        assert!(lines.iter().any(|line| line == "stage:          discover"));
        assert!(lines
            .iter()
            .any(|line| line.contains("permission_denied  denied")));
        assert!(lines
            .iter()
            .any(|line| line == "capabilities:   discover, read"));
        assert!(lines
            .iter()
            .any(|line| line == "roots:          /home/u/.qoder/projects"));
        assert!(lines
            .iter()
            .any(|line| line == "  root-0/a/b.jsonl  2048 bytes"));
    }

    #[test]
    fn provider_body_reads_api_key_from_the_environment() {
        std::env::set_var("AITOOLBOX_TEST_KEY", "sk-test");
        let fields = ProviderFields {
            name: Some("Demo".to_string()),
            base_url: Some("https://example.test".to_string()),
            model: Some("demo-model".to_string()),
            api_key_env: Some("AITOOLBOX_TEST_KEY".to_string()),
            api_key_stdin: false,
            model_discovery: None,
            json_body: None,
        };
        let body = provider_body(&fields).unwrap();
        assert_eq!(body["name"], "Demo");
        assert_eq!(body["baseUrl"], "https://example.test");
        assert_eq!(body["apiKey"], "sk-test");
    }

    #[test]
    fn provider_body_merges_over_native_json() {
        let fields = ProviderFields {
            name: Some("Renamed".to_string()),
            base_url: None,
            model: None,
            api_key_env: None,
            api_key_stdin: false,
            model_discovery: None,
            json_body: None,
        };
        let body = provider_body(&fields).unwrap();
        assert_eq!(body["name"], "Renamed");
    }

    #[test]
    fn provider_body_sends_model_discovery_and_overrides_json_body() {
        let json_path = std::env::temp_dir().join(format!(
            "aitoolbox-provider-model-discovery-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &json_path,
            r#"{"name":"Demo","modelDiscoveryEnabled":false}"#,
        )
        .unwrap();
        let fields = ProviderFields {
            name: None,
            base_url: None,
            model: None,
            api_key_env: None,
            api_key_stdin: false,
            model_discovery: Some(true),
            json_body: Some(json_path.to_string_lossy().to_string()),
        };
        let body = provider_body(&fields).unwrap();
        assert_eq!(body["name"], "Demo");
        assert_eq!(body["modelDiscoveryEnabled"], json!(true));

        // Without the flag, the JSON body's own value is left untouched.
        let passthrough = ProviderFields {
            model_discovery: None,
            ..fields
        };
        let body = provider_body(&passthrough).unwrap();
        assert_eq!(body["modelDiscoveryEnabled"], json!(false));
        let _ = std::fs::remove_file(&json_path);

        // An update that only flips the switch is still a non-empty patch.
        let update_only = ProviderFields {
            name: None,
            base_url: None,
            model: None,
            api_key_env: None,
            api_key_stdin: false,
            model_discovery: Some(false),
            json_body: None,
        };
        let body = provider_body(&update_only).unwrap();
        assert_eq!(body, json!({"modelDiscoveryEnabled": false}));
    }

    #[test]
    fn denial_families_share_exit_four_but_keep_the_server_code() {
        for code in [
            "approval_denied",
            "approval_timeout",
            "read_only",
            "unsupported",
        ] {
            let failure = Failure::from(TransportError::Denied(RemoteError {
                code: code.to_string(),
                message: "no".to_string(),
                details: None,
            }));
            assert_eq!(failure.exit_code(), 4, "{code} must exit 4");
            assert_eq!(failure.code(), code);
        }
        let execution = Failure::from(TransportError::Failed(RemoteError {
            code: "bad_request".to_string(),
            message: "fix it".to_string(),
            details: None,
        }));
        assert_eq!(execution.exit_code(), 5);
        assert_eq!(execution.code(), "bad_request");
    }

    #[test]
    fn skills_update_path_percent_encodes_the_skill_id() {
        assert_eq!(
            skill_update_path("builtin:ai-toolbox"),
            "/v1/skills/builtin%3Aai-toolbox/update"
        );
        assert_eq!(
            skill_update_path("local:my skill"),
            "/v1/skills/local%3Amy%20skill/update"
        );
    }

    #[test]
    fn skills_update_rejects_empty_id_before_connecting() {
        let cli = Cli {
            json: false,
            timeout: 120,
            control_file: Some(std::path::PathBuf::from("/nonexistent/control.json")),
            command: Command::Skills {
                command: SkillsCommand::List,
            },
        };
        let error = run_skills(&cli, &SkillsCommand::Update { id: "  ".to_string() })
            .expect_err("empty id must be rejected locally");
        assert!(
            matches!(error, Failure::Usage(ref message) if message.contains("Skill ID")),
            "unexpected failure: {error:?}"
        );
        assert_eq!(error.exit_code(), 2);
        assert_eq!(error.code(), "usage_error");
    }

    #[test]
    fn skills_update_timeout_has_a_600_second_floor() {
        assert_eq!(skills_command_timeout(&SkillsCommand::List, 120), 120);
        assert_eq!(
            skills_command_timeout(
                &SkillsCommand::Update {
                    id: "local:demo".to_string(),
                },
                120,
            ),
            600
        );
        assert_eq!(
            skills_command_timeout(
                &SkillsCommand::Update {
                    id: "local:demo".to_string(),
                },
                900,
            ),
            900
        );
    }

    #[test]
    fn failure_json_includes_details_only_when_present() {
        let plain = failure_json(&Failure::from(TransportError::Failed(RemoteError {
            code: "bad_request".to_string(),
            message: "fix it".to_string(),
            details: None,
        })));
        let plain_error = plain["error"].as_object().unwrap();
        assert_eq!(plain_error.len(), 2, "legacy two-key error shape: {plain}");
        assert!(!plain_error.contains_key("details"));
        assert_eq!(plain_error["code"], "bad_request");

        let detailed = failure_json(&Failure::from(TransportError::Failed(RemoteError {
            code: "skill_sync_failed".to_string(),
            message: "partial failure".to_string(),
            details: Some(json!({
                "skill_id": "local:demo",
                "targets": [{"tool": "a_fail", "status": "error"}]
            })),
        })));
        assert_eq!(detailed["error"]["code"], "skill_sync_failed");
        assert_eq!(detailed["error"]["message"], "partial failure");
        assert_eq!(detailed["error"]["details"]["skill_id"], "local:demo");
        assert_eq!(
            detailed["error"]["details"]["targets"][0]["tool"],
            "a_fail"
        );

        let usage = failure_json(&Failure::Usage("Skill ID cannot be empty".to_string()));
        let usage_error = usage["error"].as_object().unwrap();
        assert_eq!(usage_error.len(), 2);
        assert_eq!(usage_error["code"], "usage_error");
    }

    #[test]
    fn summarize_item_formats_managed_skills() {
        let enabled = json!({
            "id": "builtin:ai-toolbox",
            "name": "ai-toolbox",
            "source_type": "builtin",
            "central_path": "/tmp/skills/ai-toolbox",
            "enabled_tools": ["claude_code", "codex"],
            "management_enabled": true,
            "source_health": "ok"
        });
        assert_eq!(
            summarize_item(&enabled),
            "builtin:ai-toolbox  ai-toolbox  source=builtin  tools=claude_code,codex"
        );

        let disabled = json!({
            "id": "local:demo",
            "name": "demo",
            "source_type": "local",
            "central_path": "/tmp/skills/demo",
            "enabled_tools": [],
            "management_enabled": false,
            "source_health": "warning"
        });
        let line = summarize_item(&disabled);
        assert_eq!(
            line,
            "local:demo  demo  source=local  tools=-  [disabled]  health=warning"
        );
    }

    #[test]
    fn format_skill_update_result_lists_summary_and_targets() {
        let update = json!({
            "skill_id": "builtin:ai-toolbox",
            "name": "ai-toolbox",
            "content_hash": "abc123",
            "source_revision": "1.2.3",
            "content_changed": true,
            "updated_targets": ["custom_a"],
            "targets": [
                {
                    "tool": "custom_a",
                    "mode": "copy",
                    "status": "ok",
                    "target_path": "/tmp/a/ai-toolbox",
                    "synced_at": 1,
                    "error": null
                },
                {
                    "tool": "custom_b",
                    "mode": "copy",
                    "status": "error",
                    "target_path": "/tmp/b/ai-toolbox",
                    "synced_at": null,
                    "error": "disk full"
                }
            ]
        });
        let lines = format_skill_update_result(update.as_object().unwrap());
        assert_eq!(lines[0], "skill:          builtin:ai-toolbox");
        assert_eq!(lines[1], "name:           ai-toolbox");
        assert_eq!(lines[2], "hash:           abc123");
        assert_eq!(lines[3], "revision:       1.2.3");
        assert_eq!(lines[4], "changed:        yes");
        assert_eq!(lines[5], "targets:");
        assert_eq!(
            lines[6],
            "  custom_a  copy  ok  /tmp/a/ai-toolbox"
        );
        assert_eq!(
            lines[7],
            "  custom_b  copy  error  /tmp/b/ai-toolbox  disk full"
        );

        let without_revision = json!({
            "skill_id": "local:demo",
            "name": "demo",
            "content_hash": null,
            "content_revision": null,
            "content_changed": false,
            "targets": []
        });
        let lines = format_skill_update_result(without_revision.as_object().unwrap());
        assert!(lines.iter().all(|line| !line.starts_with("revision:")));
        assert_eq!(lines.last().unwrap(), "  (none)");
        assert!(lines.iter().any(|line| line == "changed:        no"));
    }

    #[test]
    fn unknown_cli_keys_are_usage_errors() {
        assert!(check_cli_key("claude").is_ok());
        assert!(check_cli_key("oh-my-pi").is_ok());
        assert!(check_cli_key("nope").is_err());
    }

    fn route_fields() -> RouteFields {
        RouteFields {
            model_id: None,
            display_name: None,
            developer: None,
            model_type: None,
            remark: None,
            strategy: None,
            sticky_mode: None,
            enabled: None,
            json_body: None,
        }
    }

    #[test]
    fn route_body_maps_shortcut_flags_to_camel_case_fields() {
        let fields = RouteFields {
            model_id: Some("smart-model".to_string()),
            display_name: Some("Smart".to_string()),
            developer: Some("Acme".to_string()),
            model_type: Some("chat".to_string()),
            remark: Some("note".to_string()),
            strategy: Some("failover".to_string()),
            sticky_mode: Some("disabled".to_string()),
            enabled: Some(false),
            json_body: None,
        };
        assert_eq!(
            route_body(&fields).unwrap(),
            json!({
                "modelId": "smart-model",
                "displayName": "Smart",
                "developer": "Acme",
                "modelType": "chat",
                "remark": "note",
                "loadBalancerStrategy": "failover",
                "stickyMode": "disabled",
                "enabled": false,
            })
        );

        // No flags and no body is an empty partial update payload.
        assert_eq!(route_body(&route_fields()).unwrap(), json!({}));
    }

    #[test]
    fn route_import_body_wraps_arrays_and_honours_merge_existing() {
        let array = json!([
            {"modelId": "m", "providerId": "p", "targetModel": "t"}
        ]);
        assert_eq!(
            route_import_body(array.clone(), false).unwrap(),
            json!({"items": array, "mergeExisting": false})
        );

        let object = json!({"items": [], "mergeExisting": false});
        assert_eq!(
            route_import_body(object.clone(), false).unwrap(),
            object,
            "without --merge-existing the object body stays untouched"
        );
        assert_eq!(
            route_import_body(object, true).unwrap()["mergeExisting"],
            true
        );

        assert!(route_import_body(json!("nope"), false).is_err());
    }

    #[test]
    fn route_settings_patch_is_empty_or_carries_only_supplied_fields() {
        assert_eq!(
            route_settings_patch(&None, &None, &None, &None).unwrap(),
            json!({})
        );
        assert_eq!(
            route_settings_patch(
                &Some("adaptive".to_string()),
                &Some("prefer_previous_channel".to_string()),
                &Some(600),
                &None,
            )
            .unwrap(),
            json!({
                "loadBalancerStrategy": "adaptive",
                "stickyMode": "prefer_previous_channel",
                "stickyTtlSecs": 600,
            })
        );
    }

    #[test]
    fn route_set_when_body_builds_typed_condition_leaves() {
        let body = build_route_set_when_body(
            None,
            Some(false),
            Some("or"),
            &[
                "prompt_tokens:lt:4000".to_string(),
                "has_image:eq:TRUE".to_string(),
                "stream:eq:false".to_string(),
                "daily_time:within:22:00-06:00".to_string(),
                "request_header.User-Agent:contains:claude/1.0".to_string(),
                "request_format:eq:openai/chat_completions".to_string(),
                "reasoning_effort:ne:HIGH".to_string(),
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "when": {
                    "enabled": false,
                    "condition": {
                        "type": "group",
                        "logic": "or",
                        "conditions": [
                            {
                                "type": "condition",
                                "field": "prompt_tokens",
                                "operator": "lt",
                                "value": 4000,
                            },
                            {
                                "type": "condition",
                                "field": "has_image",
                                "operator": "eq",
                                "value": true,
                            },
                            {
                                "type": "condition",
                                "field": "stream",
                                "operator": "eq",
                                "value": false,
                            },
                            {
                                "type": "condition",
                                "field": "daily_time",
                                "operator": "within",
                                "value": "22:00-06:00",
                            },
                            {
                                "type": "condition",
                                "field": "request_header.User-Agent",
                                "operator": "contains",
                                "value": "claude/1.0",
                            },
                            {
                                "type": "condition",
                                "field": "request_format",
                                "operator": "eq",
                                "value": "openai/chat_completions",
                            },
                            {
                                "type": "condition",
                                "field": "reasoning_effort",
                                "operator": "ne",
                                "value": "HIGH",
                            }
                        ],
                    },
                }
            })
        );

        // Conditions default to enabled=true and logic=and.
        let body = build_route_set_when_body(
            None,
            None,
            None,
            &["prompt_tokens:gte:1".to_string()],
            false,
        )
        .unwrap();
        assert_eq!(body["when"]["enabled"], true);
        assert_eq!(body["when"]["condition"]["logic"], "and");
    }

    #[test]
    fn route_set_when_body_supports_clear_and_both_json_body_shapes() {
        assert_eq!(
            build_route_set_when_body(None, None, None, &[], true).unwrap(),
            json!({"when": null})
        );

        let leaf = json!({
            "type": "condition",
            "field": "stream",
            "operator": "eq",
            "value": true,
        });
        let wrapper = json!({"when": {"enabled": true, "condition": leaf}});
        assert_eq!(
            build_route_set_when_body(Some(wrapper.clone()), None, None, &[], false).unwrap(),
            json!({"when": {"enabled": true, "condition": leaf}})
        );
        assert_eq!(
            build_route_set_when_body(
                Some(json!({"enabled": true, "condition": leaf})),
                None,
                None,
                &[],
                false,
            )
            .unwrap(),
            json!({"when": {"enabled": true, "condition": leaf}})
        );
        // --enabled overrides the wrapper's enabled flag.
        let overridden =
            build_route_set_when_body(Some(wrapper), Some(false), None, &[], false).unwrap();
        assert_eq!(overridden["when"]["enabled"], false);
        // A null `when` plus --enabled becomes an explicit object; the server
        // then validates it (enabled without a condition is a 400).
        assert_eq!(
            build_route_set_when_body(Some(json!({"when": null})), Some(true), None, &[], false)
                .unwrap(),
            json!({"when": {"enabled": true}})
        );
        assert!(
            build_route_set_when_body(Some(json!({"when": "nope"})), None, None, &[], false)
                .is_err()
        );
    }

    #[test]
    fn route_cond_parser_rejects_invalid_input_and_missing_sources() {
        for raw in [
            "prompt_tokens",
            "prompt_tokens:lt",
            ":lt:1",
            "stream::true",
            "prompt_tokens:lt:",
            "prompt_tokens:lt:abc",
            "has_video:eq:yes",
        ] {
            let error =
                build_route_set_when_body(None, None, None, &[raw.to_string()], false).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{raw}");
        }

        for (enabled, logic) in [(None, None), (Some(true), None), (None, Some("or"))] {
            let error = build_route_set_when_body(None, enabled, logic, &[], false).unwrap_err();
            assert_eq!(error.exit_code(), 2);
        }
    }

    #[test]
    fn sticky_request_helpers_build_paths_and_bodies() {
        assert_eq!(sticky_list_path(None), "/v1/plugins/model-router/sticky");
        assert_eq!(
            sticky_list_path(Some("   ")),
            "/v1/plugins/model-router/sticky"
        );
        assert_eq!(
            sticky_list_path(Some("gpt 4/o")),
            "/v1/plugins/model-router/sticky?modelId=gpt%204%2Fo"
        );

        assert_eq!(
            sticky_rebind_body(" session-1 ", " model-a ", " target-a ").unwrap(),
            json!({
                "sessionKey": "session-1",
                "modelId": "model-a",
                "targetId": "target-a",
            })
        );
        assert_eq!(
            sticky_delete_body("session-1", "model-a").unwrap(),
            json!({"sessionKey": "session-1", "modelId": "model-a"})
        );
        assert_eq!(sticky_clear_body(None).unwrap(), json!({}));
        assert_eq!(
            sticky_clear_body(Some(" model-a ")).unwrap(),
            json!({"modelId": "model-a"})
        );

        // Blank values fail locally as usage errors (exit 2).
        for result in [
            sticky_rebind_body(" ", "m", "t"),
            sticky_rebind_body("s", "", "t"),
            sticky_rebind_body("s", "m", "  "),
            sticky_delete_body("", "m"),
            sticky_delete_body("s", " "),
            sticky_clear_body(Some("  ")),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.exit_code(), 2);
        }
    }

    #[test]
    fn sticky_human_formatters_render_snapshot_and_session_view() {
        let session = json!({
            "sessionKey": "session-1",
            "sessionSource": "header",
            "modelId": "smart-model",
            "modelDisplayName": "Smart Model",
            "routeId": "route-1",
            "effectiveStickyMode": "prefer_previous_channel",
            "targetId": "target-a",
            "providerId": "custom-a",
            "providerName": "Channel A",
            "targetModel": "vendor-a",
            "accountKey": "account-1",
            "accountDisplayName": "Primary",
            "apiKeyId": "key-1",
            "apiKeyName": "Gateway Key",
            "hitCount": 3,
            "lastUsedAt": 1_700_000_000,
            "remainingSecs": 1200,
            "rebindCandidates": [{
                "targetId": "target-b",
                "providerId": "custom-b",
                "providerName": "Channel B",
                "targetModel": "vendor-b",
                "priority": 2,
                "weight": 100,
                "cooling": true,
                "rateLimitExhausted": false,
            }],
        });
        let snapshot = json!({
            "stickyMode": "prefer_previous_channel",
            "stickyTtlSecs": 1800,
            "totalCount": 1,
            "sessions": [session],
        });
        let lines = format_sticky_snapshot(snapshot.as_object().unwrap());
        assert_eq!(lines[0], "sticky mode:    prefer_previous_channel");
        assert_eq!(lines[1], "sticky ttl:     1800s");
        assert_eq!(lines[2], "sessions:       1");
        assert_eq!(
            lines[3],
            "session-1  model=smart-model  target=target-a  provider=Channel A (custom-a)  targetModel=vendor-a  account=Primary  apiKey=Gateway Key  hits=3  remaining=1200s  candidates=1"
        );

        let empty = json!({
            "stickyMode": "disabled",
            "stickyTtlSecs": 1800,
            "totalCount": 0,
            "sessions": [],
        });
        let lines = format_sticky_snapshot(empty.as_object().unwrap());
        assert_eq!(lines[3], "(none)");

        let view_lines = format_sticky_session_view(session.as_object().unwrap());
        assert_eq!(view_lines[0], "session:        session-1");
        assert_eq!(view_lines[1], "source:         header");
        assert_eq!(view_lines[2], "model:          smart-model (Smart Model)");
        assert_eq!(
            view_lines[3],
            "target:         target-a -> Channel A (custom-a) / vendor-a"
        );
        assert_eq!(view_lines[4], "sticky mode:    prefer_previous_channel");
        assert_eq!(view_lines[5], "hits:           3   remaining=1200s");
        assert_eq!(view_lines[6], "account:        Primary");
        assert_eq!(view_lines[7], "api key:        Gateway Key");
        assert_eq!(view_lines[8], "candidates:     1");
        assert_eq!(
            view_lines[9],
            "  target-b  provider=Channel B (custom-b)  model=vendor-b  priority=2  weight=100  [cooling]"
        );
    }

    #[test]
    fn channel_body_reads_the_api_key_from_the_environment() {
        std::env::set_var("AITOOLBOX_TEST_CHANNEL_KEY", "sk-channel-test");
        let fields = ChannelFields {
            name: Some("Demo".to_string()),
            protocol: Some("openai-chat".to_string()),
            base_url: Some("https://api.example.com".to_string()),
            key_strategy: Some("priority".to_string()),
            remark: Some("note".to_string()),
            enabled: Some(true),
            api_key_env: Some("AITOOLBOX_TEST_CHANNEL_KEY".to_string()),
            api_key_stdin: false,
            tags: vec!["cn".to_string(), "gpt".to_string()],
            clear_tags: false,
            endpoints: Vec::new(),
            clear_endpoints: false,
            json_body: None,
        };
        let body = channel_body(&fields).unwrap();
        assert_eq!(body["name"], "Demo");
        assert_eq!(body["protocol"], "openai-chat");
        assert_eq!(body["baseUrl"], "https://api.example.com");
        assert_eq!(body["keyStrategy"], "priority");
        assert_eq!(body["remark"], "note");
        assert_eq!(body["enabled"], true);
        assert_eq!(body["apiKey"], "sk-channel-test");
        assert_eq!(body["tags"], json!(["cn", "gpt"]));
        ensure_channel_create_fields(&body).unwrap();

        let cleared = ChannelFields {
            tags: Vec::new(),
            clear_tags: true,
            ..fields.clone()
        };
        let body = channel_body(&cleared).unwrap();
        assert_eq!(body["tags"], json!([]));

        let tags_only = ChannelFields {
            tags: vec!["cn".to_string()],
            clear_tags: false,
            ..fields
        };
        assert_eq!(channel_body(&tags_only).unwrap()["tags"], json!(["cn"]));
    }

    #[test]
    fn parses_channel_endpoint_specs_and_rejects_empty_parts() {
        assert_eq!(
            parse_channel_endpoint_spec("openai-embeddings").unwrap(),
            json!({"protocol": "openai-embeddings", "baseUrl": "", "path": ""})
        );
        assert_eq!(
            parse_channel_endpoint_spec("  jina-rerank=/v2/rerank  ").unwrap(),
            json!({"protocol": "jina-rerank", "baseUrl": "", "path": "/v2/rerank"})
        );
        assert_eq!(
            parse_channel_endpoint_spec("seedance-video@https://ark.example.com/api/v3").unwrap(),
            json!({
                "protocol": "seedance-video",
                "baseUrl": "https://ark.example.com/api/v3",
                "path": "",
            })
        );
        assert_eq!(
            parse_channel_endpoint_spec(
                "seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks"
            )
            .unwrap(),
            json!({
                "protocol": "seedance-video",
                "baseUrl": "https://ark.example.com/api/v3",
                "path": "/contents/generations/tasks",
            })
        );
        // Once '=' comes first, later '=' and '@' belong to the path.
        assert_eq!(
            parse_channel_endpoint_spec("openai-chat=/v1/chat?api-version=1&user=a@b").unwrap(),
            json!({
                "protocol": "openai-chat",
                "baseUrl": "",
                "path": "/v1/chat?api-version=1&user=a@b",
            })
        );
        assert_eq!(
            parse_channel_endpoint_spec(" openai-audio-speech @ https://tts.example.com = /v1/audio/speech ")
                .unwrap(),
            json!({
                "protocol": "openai-audio-speech",
                "baseUrl": "https://tts.example.com",
                "path": "/v1/audio/speech",
            })
        );

        for raw in [
            "",
            "   ",
            "@https://api.example.com",
            "  =/v1/x",
            "openai-chat@",
            "openai-chat@   ",
            "openai-chat=",
            "openai-chat@https://api.example.com=",
            "openai-chat@=/v1/chat",
        ] {
            let error = parse_channel_endpoint_spec(raw).unwrap_err();
            assert!(matches!(error, Failure::Usage(_)), "{raw:?}: {error:?}");
            assert_eq!(error.exit_code(), 2, "{raw:?}");
        }
    }

    #[test]
    fn channel_body_merges_and_clears_endpoints() {
        let path = write_temp_json(
            "channel-endpoints-body",
            &json!({
                "name": "Demo",
                "protocol": "typesafe-systemone",
                "baseUrl": "https://api.example.com",
                "apiKey": "sk-test",
                "endpoints": [{
                    "protocol": "openai-embeddings",
                    "baseUrl": "https://embed.example.com",
                    "path": "/v1/embeddings",
                }],
            }),
        );
        let fields = ChannelFields {
            name: None,
            protocol: None,
            base_url: None,
            key_strategy: None,
            remark: None,
            enabled: None,
            api_key_env: None,
            api_key_stdin: false,
            tags: Vec::new(),
            clear_tags: false,
            endpoints: Vec::new(),
            clear_endpoints: false,
            json_body: Some(path.to_string_lossy().to_string()),
        };

        // Neither flag keeps the --json-body endpoints untouched.
        let body = channel_body(&fields).unwrap();
        assert_eq!(
            body["endpoints"],
            json!([{
                "protocol": "openai-embeddings",
                "baseUrl": "https://embed.example.com",
                "path": "/v1/embeddings",
            }])
        );

        // Explicit --endpoint flags replace the whole array.
        let replaced = ChannelFields {
            endpoints: vec![
                "seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks"
                    .to_string(),
                "openai-audio-speech=/v1/audio/speech".to_string(),
            ],
            ..fields.clone()
        };
        let body = channel_body(&replaced).unwrap();
        assert_eq!(
            body["endpoints"],
            json!([
                {
                    "protocol": "seedance-video",
                    "baseUrl": "https://ark.example.com/api/v3",
                    "path": "/contents/generations/tasks",
                },
                {
                    "protocol": "openai-audio-speech",
                    "baseUrl": "",
                    "path": "/v1/audio/speech",
                },
            ])
        );

        // --clear-endpoints overrides the --json-body array with [].
        let cleared = ChannelFields {
            clear_endpoints: true,
            ..fields.clone()
        };
        assert_eq!(channel_body(&cleared).unwrap()["endpoints"], json!([]));

        // An invalid spec fails locally before any request.
        let invalid = ChannelFields {
            endpoints: vec!["openai-chat=".to_string()],
            ..fields
        };
        assert_eq!(channel_body(&invalid).unwrap_err().exit_code(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn channel_summary_and_detail_show_endpoints() {
        let base = json!({
            "id": "custom-demo",
            "name": "Demo",
            "protocol": "typesafe-systemone",
            "keyCount": 1,
            "referencedRouteCount": 0,
            "enabled": true,
        });
        assert_eq!(
            summarize_custom_channel(base.as_object().unwrap()),
            "Demo  custom-demo  typesafe-systemone  keys=1  routes=0  [enabled]"
        );

        let with_empty = json!({
            "id": "custom-demo",
            "name": "Demo",
            "protocol": "typesafe-systemone",
            "keyCount": 1,
            "referencedRouteCount": 0,
            "endpoints": [],
            "enabled": true,
        });
        assert_eq!(
            summarize_custom_channel(with_empty.as_object().unwrap()),
            "Demo  custom-demo  typesafe-systemone  keys=1  routes=0  [enabled]"
        );

        let with_endpoints = json!({
            "id": "custom-demo",
            "name": "Demo",
            "protocol": "typesafe-systemone",
            "keyCount": 1,
            "referencedRouteCount": 0,
            "endpoints": [
                {
                    "protocol": "openai-embeddings",
                    "baseUrl": "https://embed.example.com",
                    "path": "/v1/embeddings",
                },
                {
                    "protocol": "jina-rerank",
                    "baseUrl": "",
                    "path": "/v2/rerank",
                },
                {
                    "protocol": "seedance-video",
                    "baseUrl": "",
                    "path": "",
                },
            ],
            "tags": ["cn"],
            "enabled": true,
        });
        let object = with_endpoints.as_object().unwrap();
        assert_eq!(
            summarize_custom_channel(object),
            "Demo  custom-demo  typesafe-systemone  keys=1  routes=0  endpoints=3  tags=cn  [enabled]"
        );
        assert_eq!(
            format_channel_detail(object),
            vec![
                "Demo  custom-demo  typesafe-systemone  keys=1  routes=0  endpoints=3  tags=cn  [enabled]".to_string(),
                "endpoints:".to_string(),
                "  openai-embeddings  baseUrl=https://embed.example.com  path=/v1/embeddings".to_string(),
                "  jina-rerank  path=/v2/rerank".to_string(),
                "  seedance-video".to_string(),
            ]
        );
        assert_eq!(
            format_channel_detail(base.as_object().unwrap()),
            vec!["Demo  custom-demo  typesafe-systemone  keys=1  routes=0  [enabled]".to_string()]
        );
    }

    #[test]
    fn channel_create_requires_name_protocol_url_and_key() {
        let error = ensure_channel_create_fields(&json!({"name": "Demo"})).unwrap_err();
        assert_eq!(error.exit_code(), 2);

        let complete = json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
        });
        assert!(ensure_channel_create_fields(&complete).is_ok());

        // `apiKeys` is the server-side alternative to a single apiKey.
        let with_list = json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKeys": ["sk-a", "sk-b"],
        });
        assert!(ensure_channel_create_fields(&with_list).is_ok());

        let empty_list = json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKeys": ["  "],
        });
        assert!(ensure_channel_create_fields(&empty_list).is_err());
    }

    #[test]
    fn channel_usage_config_body_accepts_inline_json_and_files() {
        assert_eq!(
            channel_usage_config_body(None, None).unwrap_err().exit_code(),
            2
        );

        let inline = channel_usage_config_body(Some(r#"{"enabled": true, "mode": "builtin"}"#), None)
            .unwrap();
        assert_eq!(inline["enabled"], true);
        assert_eq!(inline["mode"], "builtin");

        let inline_padded = channel_usage_config_body(Some("  {\"timeoutSecs\": 15}"), None).unwrap();
        assert_eq!(inline_padded["timeoutSecs"], 15);

        let path = std::env::temp_dir().join(format!(
            "aitoolbox-usage-config-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, r#"{"mode": "path"}"#).unwrap();
        let from_file = channel_usage_config_body(None, Some(path.to_str().unwrap())).unwrap();
        assert_eq!(from_file["mode"], "path");
        let from_json_body = channel_usage_config_body(Some(path.to_str().unwrap()), None).unwrap();
        assert_eq!(from_json_body["mode"], "path");
        let _ = std::fs::remove_file(&path);

        let error = channel_usage_config_body(Some("{not json"), None).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error =
            channel_usage_config_body(Some(r#"["not","an","object"]"#), None).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error = channel_usage_config_body(None, Some(path.to_str().unwrap())).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn channel_refresh_usage_body_only_includes_non_empty_key_ref() {
        assert_eq!(channel_refresh_usage_body(None).unwrap(), json!({}));
        assert_eq!(
            channel_refresh_usage_body(Some(" 0123456789abcdef ")).unwrap(),
            json!({ "keyRef": "0123456789abcdef" })
        );
        assert_eq!(
            channel_refresh_usage_body(Some("__account__")).unwrap(),
            json!({ "keyRef": "__account__" })
        );
        let error = channel_refresh_usage_body(Some("   ")).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn summarize_item_formats_usage_templates_and_quotas() {
        assert_eq!(
            summarize_item(&json!({
                "id": "deepseek",
                "category": "balance",
                "label": "DeepSeek",
                "accountScope": false,
                "requiresAccessToken": false,
                "requiresUserId": false,
                "defaultHosts": ["api.deepseek.com"],
            })),
            "deepseek  DeepSeek  (balance)  hosts=api.deepseek.com"
        );
        assert_eq!(
            summarize_item(&json!({
                "channelId": "custom-1",
                "accountScope": true,
                "entries": [{
                    "keyPreview": "sk-a...1234",
                    "source": "builtin",
                    "ok": true,
                    "stale": false,
                    "items": [{"display": "$3.50"}],
                }],
                "updatedAt": "2026-01-01T00:00:00Z",
            })),
            "custom-1  entries=1  [account]  updated=2026-01-01T00:00:00Z"
        );

        let lines = format_channel_quota_record(
            json!({
                "channelId": "custom-1",
                "entries": [{ "keyPreview": "sk-a...1234", "source": "builtin", "ok": true }],
            })
            .as_object()
            .unwrap(),
        );
        assert!(lines[1].contains("sk-a...1234"), "{lines:?}");
        assert!(lines[1].contains("source=builtin"), "{lines:?}");
        assert!(lines[1].contains("[ok]"), "{lines:?}");

        let detect = format_usage_detect(
            json!({
                "matched": true,
                "templateId": "newapi_token",
                "reason": "probe_newapi",
                "baseUrl": "https://relay.example.com",
                "preview": {"items": [{"display": "$12.50"}], "error": null},
            })
            .as_object()
            .unwrap(),
        );
        assert!(detect.iter().any(|line| line.contains("matched:        yes")), "{detect:?}");
        assert!(detect.iter().any(|line| line.contains("newapi_token")), "{detect:?}");
        assert!(detect.iter().any(|line| line.contains("$12.50")), "{detect:?}");
    }

    #[test]
    fn summarize_model_routes_channels_and_test_results() {
        assert_eq!(
            summarize_item(&json!({
                "id": "route-1",
                "modelId": "smart-model",
                "displayName": "Smart",
                "enabled": true,
                "loadBalancerStrategy": "failover",
                "targets": [{"providerId": "a"}, {"providerId": "b"}],
            })),
            "smart-model  Smart  [enabled]  targets=2  strategy=failover"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "route-2",
                "modelId": "draft-model",
                "displayName": "",
                "enabled": false,
                "loadBalancerStrategy": "default",
                "targets": [],
            })),
            "draft-model  [disabled]  targets=0"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "route-3",
                "modelId": "gated-model",
                "displayName": "",
                "enabled": true,
                "loadBalancerStrategy": "default",
                "targets": [
                    {"providerId": "a", "when": {"enabled": true, "condition": {}}},
                    {"providerId": "b", "when": {"enabled": false, "condition": {}}},
                    {"providerId": "c"},
                ],
            })),
            "gated-model  [enabled]  targets=3 (1 conditional)"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "custom-demo",
                "name": "Demo",
                "protocol": "openai-chat",
                "keyCount": 2,
                "referencedRouteCount": 1,
                "enabled": true,
            })),
            "Demo  custom-demo  openai-chat  keys=2  routes=1  [enabled]"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "custom-tagged",
                "name": "Tagged",
                "protocol": "anthropic",
                "keyCount": 1,
                "referencedRouteCount": 0,
                "tags": ["cn", " gpt ", ""],
                "enabled": false,
            })),
            "Tagged  custom-tagged  anthropic  keys=1  routes=0  tags=cn,gpt  [disabled]"
        );
        assert_eq!(
            summarize_item(&json!({
                "id": "custom-empty-tags",
                "name": "Empty",
                "protocol": "gemini",
                "keyCount": 1,
                "referencedRouteCount": 0,
                "tags": ["  ", ""],
                "enabled": true,
            })),
            "Empty  custom-empty-tags  gemini  keys=1  routes=0  [enabled]"
        );
        assert_eq!(
            summarize_item(&json!({
                "modelId": "model-a",
                "success": true,
                "latencyMs": 123,
            })),
            "model-a  [ok]  123ms"
        );
        assert_eq!(
            summarize_item(&json!({
                "modelId": "model-b",
                "success": false,
                "error": "unauthorized",
            })),
            "model-b  [failed]  unauthorized"
        );

        // Full channel responses always include `models: [...]`; human
        // formatting must still summarize the channel instead of dumping the
        // nested models array.
        let full_channel = json!({
            "id": "custom-demo",
            "name": "Demo",
            "protocol": "openai-chat",
            "keyCount": 2,
            "referencedRouteCount": 1,
            "enabled": true,
            "models": [{"id": "gpt-4o", "name": "GPT-4o"}],
        });
        assert_eq!(
            format_routing_object_human(&full_channel, full_channel.as_object().unwrap())
                .as_deref(),
            Some("Demo  custom-demo  openai-chat  keys=2  routes=1  [enabled]")
        );
        let empty_models_channel = json!({
            "id": "custom-empty",
            "name": "Empty",
            "protocol": "anthropic",
            "keyCount": 1,
            "referencedRouteCount": 0,
            "enabled": false,
            "models": [],
        });
        assert_eq!(
            format_routing_object_human(
                &empty_models_channel,
                empty_models_channel.as_object().unwrap()
            )
            .as_deref(),
            Some("Empty  custom-empty  anthropic  keys=1  routes=0  [disabled]")
        );
    }

    fn persona_settings_fields() -> PersonaSettingsFields {
        PersonaSettingsFields {
            enabled: None,
            active: None,
            apply_target: None,
            sync_prompt_clis: None,
            mode: None,
            append_position: None,
            scope_mode: None,
            scope_targets: None,
            skip_subagents: None,
            show_in_tray: None,
            github_mirror: None,
            json_body: None,
        }
    }

    fn persona_create_fields() -> PersonaCreateFields {
        PersonaCreateFields {
            id: "demo".to_string(),
            name: "Demo".to_string(),
            description: None,
            body: None,
            file: None,
            harness: None,
            model: None,
            order: None,
            json_body: None,
        }
    }

    #[test]
    fn persona_create_body_requires_a_body_and_flags_win() {
        let fields = PersonaCreateFields {
            body: Some("Body".to_string()),
            ..persona_create_fields()
        };
        assert_eq!(
            persona_create_body(&fields).unwrap(),
            json!({"id": "demo", "name": "Demo", "body": "Body"})
        );

        let error = persona_create_body(&persona_create_fields()).unwrap_err();
        assert_eq!(error.exit_code(), 2);

        let fields = PersonaCreateFields {
            description: Some("Desc".to_string()),
            body: Some("Body".to_string()),
            ..persona_create_fields()
        };
        assert_eq!(
            persona_create_body(&fields).unwrap()["description"],
            "Desc"
        );

        // A blank body is not a valid persona.
        let fields = PersonaCreateFields {
            body: Some("   ".to_string()),
            ..persona_create_fields()
        };
        assert_eq!(persona_create_body(&fields).unwrap_err().exit_code(), 2);
    }

    #[test]
    fn persona_update_body_rejects_an_empty_patch_and_splits_stdin_sources() {
        let fields = PersonaUpdateFields {
            name: None,
            description: None,
            body: None,
            file: None,
            harness: None,
            model: None,
            order: None,
            json_body: None,
        };
        assert_eq!(persona_update_body(&fields).unwrap_err().exit_code(), 2);

        let fields = PersonaUpdateFields {
            name: Some("Renamed".to_string()),
            description: None,
            body: None,
            file: None,
            harness: None,
            model: None,
            order: None,
            json_body: None,
        };
        assert_eq!(
            persona_update_body(&fields).unwrap(),
            json!({"name": "Renamed"})
        );

        let fields = PersonaUpdateFields {
            name: None,
            description: None,
            body: None,
            file: Some("-".to_string()),
            harness: None,
            model: None,
            order: None,
            json_body: Some("-".to_string()),
        };
        let err = persona_update_body(&fields).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(format!("{err:?}").contains("both read stdin"));
    }

    #[test]
    fn persona_settings_patch_maps_every_flag() {
        assert_eq!(
            persona_settings_patch(&persona_settings_fields()).unwrap(),
            json!({})
        );

        let fields = PersonaSettingsFields {
            enabled: Some(true),
            active: Some("terse".to_string()),
            apply_target: Some(PersonaApplyTarget::GatewayAndPrompts),
            sync_prompt_clis: Some("codex, kimi, codex".to_string()),
            mode: Some(PersonaMode::Strict),
            append_position: Some(PersonaAppendPosition::Append),
            scope_mode: Some(PersonaScopeMode::Include),
            scope_targets: Some("codex, claude".to_string()),
            skip_subagents: Some(true),
            show_in_tray: Some(false),
            github_mirror: Some("https://gh-proxy.com".to_string()),
            json_body: None,
        };
        assert_eq!(
            persona_settings_patch(&fields).unwrap(),
            json!({
                "enabled": true,
                "activePersonaId": "terse",
                "applyTarget": "gateway_and_prompts",
                "syncPromptClis": ["codex", "kimi", "codex"],
                "defaultMode": "strict",
                "appendPosition": "append",
                "scopeMode": "include",
                "scopeTargets": ["codex", "claude"],
                "skipSubagents": true,
                "showInTray": false,
                "githubMirror": "https://gh-proxy.com",
            })
        );

        // An explicit empty string clears the sync list.
        let fields = PersonaSettingsFields {
            apply_target: Some(PersonaApplyTarget::GatewayOnly),
            sync_prompt_clis: Some(String::new()),
            ..persona_settings_fields()
        };
        assert_eq!(
            persona_settings_patch(&fields).unwrap(),
            json!({
                "applyTarget": "gateway_only",
                "syncPromptClis": [],
            })
        );
    }

    #[test]
    fn persona_import_body_uses_the_api_kind_names() {
        let fields = PersonaImportFields {
            kind: PersonaImportKind::LocalDir,
            source: None,
            dir: Some("./personas".to_string()),
            file: None,
            id: None,
            name: None,
            mirror: None,
            overwrite: Some(false),
            clear_mirror: false,
        };
        assert_eq!(
            persona_import_body(&fields).unwrap(),
            json!({"kind": "local_dir", "dirPath": "./personas", "overwrite": false})
        );

        let fields = PersonaImportFields {
            kind: PersonaImportKind::Github,
            source: Some("owner/repo".to_string()),
            dir: None,
            file: None,
            id: Some("demo".to_string()),
            name: Some("Demo".to_string()),
            mirror: Some(String::new()),
            overwrite: None,
            clear_mirror: false,
        };
        assert_eq!(
            persona_import_body(&fields).unwrap(),
            json!({
                "kind": "github",
                "source": "owner/repo",
                "id": "demo",
                "name": "Demo",
                "mirror": "",
            })
        );
    }

    #[test]
    fn command_parse_accepts_quoted_paths() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "config",
            "set",
            "--cli",
            "codex",
            "--file",
            "-",
            "--mode",
            "replace",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Config {
                command: ConfigCommand::Set { .. }
            }
        ));
    }

    #[test]
    fn pricing_body_merges_flags_over_the_json_body() {
        let body = pricing_body(
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(body.exit_code(), 2);

        let body = pricing_body(
            Some("gpt-5"),
            Some("GPT-5"),
            Some("1.25"),
            Some("10"),
            Some("0.125"),
            Some("1.5"),
            None,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "model_id": "gpt-5",
                "display_name": "GPT-5",
                "input_cost_per_million": "1.25",
                "output_cost_per_million": "10",
                "cache_read_cost_per_million": "0.125",
                "cache_creation_cost_per_million": "1.5",
            })
        );
    }

    #[test]
    fn pricing_body_requires_a_source_even_without_a_model_flag() {
        // A transient file keeps the merge behaviour observable.
        let path = std::env::temp_dir().join("aitoolbox-pricing-body-test.json");
        std::fs::write(&path, "{\"modelId\":\"body-model\",\"input\":\"1\",\"output\":\"2\"}")
            .unwrap();
        let body = pricing_body(
            Some("flag-model"),
            None,
            None,
            None,
            None,
            None,
            Some(path.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(body["modelId"], "body-model");
        assert_eq!(body["model_id"], "flag-model");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn pricing_paths_encode_query_values() {
        assert_eq!(pricing_list_path(None), "/v1/gateway/pricing");
        assert_eq!(pricing_list_path(Some("  ")), "/v1/gateway/pricing");
        assert_eq!(
            pricing_list_path(Some(" gpt 5 ")),
            "/v1/gateway/pricing?query=gpt%205"
        );
        assert_eq!(
            pricing_resolve_path("anthropic/gpt-5"),
            "/v1/gateway/pricing/resolve?model=anthropic%2Fgpt-5"
        );
        assert_eq!(
            pricing_delete_path("gpt 5"),
            "/v1/gateway/pricing?model=gpt%205"
        );
    }

    #[test]
    fn pricing_sync_summary_lists_count_source_and_attempts() {
        let result = json!({
            "inserted_count": 12,
            "source_url": "https://mirror.test/pricing.json",
            "attempts": [
                {"url": "https://primary.test/pricing.json", "error": "timed out"},
                {"url": "https://mirror.test/pricing.json", "error": null},
            ],
        });
        assert_eq!(
            format_pricing_sync(result.as_object().unwrap()),
            vec![
                "inserted:       12".to_string(),
                "source:         https://mirror.test/pricing.json".to_string(),
                "attempt:        https://primary.test/pricing.json  timed out".to_string(),
                "attempt:        https://mirror.test/pricing.json  ok".to_string(),
            ]
        );
    }

    #[test]
    fn catalog_status_summary_shows_source_counts_and_timestamp() {
        let result = json!({
            "source": "cache",
            "updatedAt": "2026-12-16T08:00:00+08:00",
            "providerCount": 34,
            "modelCount": 2310,
        });
        assert_eq!(
            format_catalog_status(result.as_object().unwrap()),
            vec![
                "source:         cache".to_string(),
                "providers:      34".to_string(),
                "models:         2310".to_string(),
                "updated at:     2026-12-16T08:00:00+08:00".to_string(),
            ]
        );

        let bundled = json!({
            "source": "bundled",
            "updatedAt": null,
            "providerCount": 20,
            "modelCount": 900,
        });
        let lines = format_catalog_status(bundled.as_object().unwrap());
        assert_eq!(lines[0], "source:         bundled");
        assert!(lines.iter().any(|line| line.contains("updated at:     never")), "{lines:?}");
    }

    #[test]
    fn summarize_item_shows_pricing_rows_and_resolutions() {
        assert_eq!(
            summarize_item(&json!({
                "model_id": "gpt-5",
                "display_name": "GPT-5",
                "input_cost_per_million": "1.25",
                "output_cost_per_million": "10",
                "cache_read_cost_per_million": "0.125",
                "cache_creation_cost_per_million": "0",
            })),
            "gpt-5  GPT-5  in=$1.25/M out=$10/M cache-read=$0.125/M cache-write=$0/M"
        );
        let resolved = json!({
            "modelId": "anthropic/gpt-5",
            "matchedModelId": "gpt-5",
            "matchKind": "fallback",
            "input": 1.25,
            "output": 10.0,
            "cacheRead": 0.0,
            "cacheWrite": 0.0,
        });
        assert_eq!(
            summarize_pricing_resolve(resolved.as_object().unwrap()),
            "anthropic/gpt-5  [fallback]  matched=gpt-5  in=$1.25/M out=$10.0/M \
             cache-read=$0.0/M cache-write=$0.0/M"
        );
    }

    #[test]
    fn api_key_bodies_map_cli_flags() {
        let no_limits = ApiKeyLimitArgs::default();
        assert_eq!(
            api_key_create_body("Primary", None, None, &[], None, &[], &[], false, &no_limits),
            json!({"name": "Primary", "enabled": true})
        );
        // Legacy flags without an explicit scope keep sending only the list.
        assert_eq!(
            api_key_create_body(
                "Primary",
                Some("note"),
                None,
                &["channel-a".to_string(), "channel-b".to_string()],
                None,
                &[],
                &["192.0.2.0/24".to_string()],
                true,
                &no_limits,
            ),
            json!({
                "name": "Primary",
                "remark": "note",
                "allowedChannelIds": ["channel-a", "channel-b"],
                "allowedIps": ["192.0.2.0/24"],
                "enabled": false,
            })
        );
        assert_eq!(
            api_key_create_body(
                "Scoped",
                None,
                Some(ApiKeyScope::Selected),
                &["channel-a".to_string()],
                None,
                &[],
                &[],
                false,
                &no_limits,
            ),
            json!({
                "name": "Scoped",
                "channelScope": "selected",
                "allowedChannelIds": ["channel-a"],
                "enabled": true,
            })
        );
        for (scope, expected) in [
            (ApiKeyScope::All, "all"),
            (ApiKeyScope::None, "none"),
        ] {
            assert_eq!(
                api_key_create_body("Scoped", None, Some(scope), &[], None, &[], &[], false, &no_limits),
                json!({
                    "name": "Scoped",
                    "channelScope": expected,
                    "enabled": true,
                })
            );
        }
        // `--tool` without `--tool-scope` implies `selected` and trims entries.
        assert_eq!(
            api_key_create_body(
                "search-only",
                None,
                Some(ApiKeyScope::None),
                &[],
                None,
                &[" web_search ".to_string(), "web_fetch".to_string()],
                &[],
                false,
                &no_limits,
            ),
            json!({
                "name": "search-only",
                "channelScope": "none",
                "toolScope": "selected",
                "allowedToolNames": ["web_search", "web_fetch"],
                "enabled": true,
            })
        );
        assert_eq!(
            api_key_create_body(
                "Tools",
                None,
                None,
                &[],
                Some(ApiKeyScope::All),
                &[],
                &[],
                false,
                &no_limits,
            ),
            json!({"name": "Tools", "toolScope": "all", "enabled": true})
        );
        assert_eq!(
            api_key_create_body(
                "Tools",
                None,
                None,
                &[],
                Some(ApiKeyScope::None),
                &[],
                &[],
                false,
                &no_limits,
            ),
            json!({"name": "Tools", "toolScope": "none", "enabled": true})
        );

        assert_eq!(
            api_key_update_body(
                Some("Renamed"),
                None,
                None,
                &[],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"name": "Renamed"})
        );
        assert_eq!(
            api_key_update_body(
                None,
                Some(""),
                None,
                &[],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"remark": ""})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                None,
                &["channel-a".to_string()],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"allowedChannelIds": ["channel-a"]})
        );
        assert_eq!(
            api_key_update_body(
                None, None, None, &[], true, None, &[], false, &[], false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"allowedChannelIds": []})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                None,
                &[],
                false,
                None,
                &[],
                false,
                &["10.0.0.0/8".to_string()],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"allowedIps": ["10.0.0.0/8"]})
        );
        assert_eq!(
            api_key_update_body(
                None, None, None, &[], false, None, &[], false, &[], true,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"allowedIps": []})
        );

        // Scope updates: channels only, tools only, or both.
        assert_eq!(
            api_key_update_body(
                None,
                None,
                Some(ApiKeyScope::Selected),
                &["channel-a".to_string()],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"channelScope": "selected", "allowedChannelIds": ["channel-a"]})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                Some(ApiKeyScope::Selected),
                &[],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"channelScope": "selected"})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                Some(ApiKeyScope::All),
                &[],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"channelScope": "all"})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                Some(ApiKeyScope::None),
                &[],
                false,
                None,
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"channelScope": "none"})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                None,
                &[],
                false,
                None,
                &[" web_search".to_string(), "web_fetch ".to_string()],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"toolScope": "selected", "allowedToolNames": ["web_search", "web_fetch"]})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                None,
                &[],
                false,
                Some(ApiKeyScope::Selected),
                &["web_search".to_string()],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"toolScope": "selected", "allowedToolNames": ["web_search"]})
        );
        assert_eq!(
            api_key_update_body(
                None,
                None,
                None,
                &[],
                false,
                Some(ApiKeyScope::None),
                &[],
                false,
                &[],
                false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"toolScope": "none"})
        );
        assert_eq!(
            api_key_update_body(
                None, None, None, &[], false, None, &[], true, &[], false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap(),
            json!({"toolScope": "all", "allowedToolNames": []})
        );

        // No change flag is a local usage error (exit code 2), not a request.
        assert_eq!(
            api_key_update_body(
                None, None, None, &[], false, None, &[], false, &[], false,
                &no_limits,
                false,
                false,
                false,
            )
            .unwrap_err()
            .exit_code(),
            2
        );

        assert_eq!(
            api_key_network_body(Some(true), &[], false).unwrap(),
            json!({"allowRemote": true})
        );
        assert_eq!(
            api_key_network_body(
                None,
                &["192.0.2.0/24".to_string(), "fd00::/8".to_string()],
                false
            )
            .unwrap(),
            json!({"allowedIps": ["192.0.2.0/24", "fd00::/8"]})
        );
        assert_eq!(
            api_key_network_body(None, &[], true).unwrap(),
            json!({"allowedIps": []})
        );
        assert_eq!(
            api_key_network_body(None, &[], false)
                .unwrap_err()
                .exit_code(),
            2
        );

        assert_eq!(api_key_path("key-1"), "/v1/plugins/api-keys/key-1");
        assert_eq!(
            api_key_path("key/with slash"),
            "/v1/plugins/api-keys/key%2Fwith%20slash"
        );
    }

    #[test]
    fn api_key_limit_body_flags_map_to_request_fields() {
        // Create only sends explicitly passed limit fields.
        let limits = ApiKeyLimitArgs {
            max_total_cost_usd: Some(" 10.50 "),
            max_total_requests: Some(100),
            window_mode: Some(" sliding "),
            rpm: Some(60),
            rph: Some(1000),
            rpd: Some(10000),
            tpm: Some(200000),
            max_concurrent: Some(4),
            queue_size: Some(8),
            queue_timeout_ms: Some(30000),
        };
        let body = api_key_create_body(
            "Limited",
            None,
            None,
            &[],
            None,
            &[],
            &[],
            false,
            &limits,
        );
        assert_eq!(
            body,
            json!({
                "name": "Limited",
                "enabled": true,
                "maxTotalCostUsd": "10.50",
                "maxTotalRequests": 100,
                "rateLimit": {
                    "windowMode": "sliding",
                    "rpm": 60,
                    "rph": 1000,
                    "rpd": 10000,
                    "tpm": 200000,
                    "maxConcurrent": 4,
                    "queueSize": 8,
                    "queueTimeoutMs": 30000,
                },
            })
        );

        // A partial rate limit only carries the passed keys.
        let partial = ApiKeyLimitArgs {
            rpm: Some(10),
            max_concurrent: Some(2),
            ..ApiKeyLimitArgs::default()
        };
        let body = api_key_create_body(
            "Partial",
            None,
            None,
            &[],
            None,
            &[],
            &[],
            false,
            &partial,
        );
        assert_eq!(
            body,
            json!({
                "name": "Partial",
                "enabled": true,
                "rateLimit": {"rpm": 10, "maxConcurrent": 2},
            })
        );
        assert!(body.get("maxTotalCostUsd").is_none());
        assert!(body.get("maxTotalRequests").is_none());

        // Update sends only the limit flags it was given.
        let body = api_key_update_body(
            None,
            None,
            None,
            &[],
            false,
            None,
            &[],
            false,
            &[],
            false,
            &partial,
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!(body, json!({"rateLimit": {"rpm": 10, "maxConcurrent": 2}}));

        // Clear flags send the clearing values.
        let no_limits = ApiKeyLimitArgs::default();
        let body = api_key_update_body(
            None,
            None,
            None,
            &[],
            false,
            None,
            &[],
            false,
            &[],
            false,
            &no_limits,
            true,
            true,
            true,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({"maxTotalCostUsd": "", "maxTotalRequests": 0, "rateLimit": {}})
        );

        // A clear flag alone counts as a change and is not a usage error.
        for (clear_cost, clear_requests, clear_rate_limit) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert!(
                api_key_update_body(
                    None,
                    None,
                    None,
                    &[],
                    false,
                    None,
                    &[],
                    false,
                    &[],
                    false,
                    &no_limits,
                    clear_cost,
                    clear_requests,
                    clear_rate_limit,
                )
                .is_ok()
            );
        }

        // The empty-update usage error lists the new flags.
        let error = api_key_update_body(
            None, None, None, &[], false, None, &[], false, &[], false, &no_limits, false,
            false, false,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let Failure::Usage(message) = error else {
            panic!("expected usage error");
        };
        for flag in [
            "--max-total-cost-usd",
            "--clear-max-total-cost-usd",
            "--max-total-requests",
            "--clear-max-total-requests",
            "--window-mode",
            "--rpm",
            "--queue-timeout-ms",
            "--clear-rate-limit",
        ] {
            assert!(message.contains(flag), "{flag}: {message}");
        }
    }

    #[test]
    fn api_key_human_output_shows_limits_only_when_configured() {
        let configured = json!({
            "id": "key-1",
            "name": "Limited",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "allowedIps": [],
            "rateLimit": {"windowMode": "sliding", "rpm": 10, "maxConcurrent": 2},
            "maxTotalCostUsd": "10",
            "maxTotalRequests": 100,
            "usage": {
                "requestCount": 1,
                "totalTokens": 10,
                "totalCostUsd": "0.010000"
            }
        });
        let line = summarize_api_key(configured.as_object().unwrap());
        assert!(
            line.contains("rate-limit=window=sliding rpm=10 maxConcurrent=2"),
            "{line}"
        );
        assert!(line.contains("max-cost=$10"), "{line}");
        assert!(line.contains("max-requests=100"), "{line}");

        let lines = format_api_key_detail(configured.as_object().unwrap());
        assert!(
            lines.contains(
                &"rate limit:     window=sliding rpm=10 maxConcurrent=2".to_string()
            ),
            "{lines:?}"
        );
        assert!(
            lines.contains(&"max cost:       $10".to_string()),
            "{lines:?}"
        );
        assert!(
            lines.contains(&"max requests:   100".to_string()),
            "{lines:?}"
        );

        // Unconfigured keys add no extra segments or lines.
        let plain = json!({
            "id": "key-2",
            "name": "Plain",
            "keyPreview": "sk-atb-••••••••wxyz",
            "enabled": true,
            "allowedIps": [],
            "usage": {
                "requestCount": 0,
                "totalTokens": 0,
                "totalCostUsd": "0.000000"
            }
        });
        let line = summarize_api_key(plain.as_object().unwrap());
        assert!(!line.contains("rate-limit="), "{line}");
        assert!(!line.contains("max-cost="), "{line}");
        assert!(!line.contains("max-requests="), "{line}");
        let lines = format_api_key_detail(plain.as_object().unwrap());
        assert!(!lines.iter().any(|line| line.starts_with("rate limit:")));
        assert!(!lines.iter().any(|line| line.starts_with("max cost:")));
        assert!(!lines.iter().any(|line| line.starts_with("max requests:")));
    }

    #[test]
    fn api_key_limit_status_and_reset_human_output() {
        let status = json!({
            "apiKeyId": "key-1",
            "configured": true,
            "exhausted": false,
            "rateLimitConfig": {"windowMode": "sliding", "rpm": 10, "maxConcurrent": 2},
            "rateLimit": {
                "channelId": "key-1",
                "exhausted": false,
                "overall": {
                    "subjectKey": "",
                    "exhausted": false,
                    "rpm": {"current": 3, "limit": 10},
                    "concurrency": {"inFlight": 1, "waiting": 0, "maxConcurrent": 2}
                }
            },
            "totalCostUsd": "1.250000",
            "maxTotalCostUsd": "10",
            "costQuotaExhausted": false,
            "totalRequests": 12,
            "maxTotalRequests": 100,
            "requestQuotaExhausted": false
        });
        let lines = format_api_key_limit_status(status.as_object().unwrap());
        assert_eq!(lines[0], "key:            key-1  [available]");
        assert_eq!(lines[1], "configured:     yes");
        assert_eq!(
            lines[2],
            "rate limit:     window=sliding rpm=10 maxConcurrent=2"
        );
        assert_eq!(
            lines[3],
            "overall:        rpm=3/10 concurrency=1/2 waiting=0"
        );
        assert_eq!(lines[4], "cost:           $1.250000 / $10");
        assert_eq!(lines[5], "requests:       12 / 100");

        let exhausted = json!({
            "apiKeyId": "key-1",
            "configured": true,
            "exhausted": true,
            "totalCostUsd": "10.000000",
            "maxTotalCostUsd": "10",
            "costQuotaExhausted": true,
            "totalRequests": 5,
            "maxTotalRequests": 5,
            "requestQuotaExhausted": true
        });
        let lines = format_api_key_limit_status(exhausted.as_object().unwrap());
        assert_eq!(lines[0], "key:            key-1  [exhausted]");
        assert_eq!(lines[2], "rate limit:     (none)");
        assert_eq!(lines[3], "cost:           $10.000000 / $10  [exhausted]");
        assert_eq!(lines[4], "requests:       5 / 5  [exhausted]");

        let unconfigured = json!({
            "apiKeyId": "key-2",
            "configured": false,
            "exhausted": false,
            "totalCostUsd": "0.000000",
            "costQuotaExhausted": false,
            "totalRequests": 0,
            "requestQuotaExhausted": false
        });
        let lines = format_api_key_limit_status(unconfigured.as_object().unwrap());
        assert_eq!(lines[1], "configured:     no");
        assert_eq!(lines[3], "cost:           $0.000000 / -");
        assert_eq!(lines[4], "requests:       0 / -");

        let reset = json!({"id": "key-1", "reset": true});
        assert_eq!(
            format_api_key_reset_lines(reset.as_object().unwrap()),
            Some(vec![
                "key:            key-1".to_string(),
                "reset:          yes".to_string(),
            ])
        );
        // Channel rate-limit resets carry `channelId`, not `id`.
        let channel_reset = json!({"channelId": "custom-1", "reset": true});
        assert_eq!(
            format_api_key_reset_lines(channel_reset.as_object().unwrap()),
            None
        );
        assert_eq!(
            format_api_key_reset_lines(json!({"id": "key-1"}).as_object().unwrap()),
            None
        );
    }

    #[test]
    fn api_key_limit_requests_send_expected_paths_and_bodies() {
        let view = json!({
            "id": "key-1",
            "name": "Limited",
            "keyPrefix": "sk-atb-",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "allowedChannelIds": [],
            "allowedIps": [],
        });
        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "create",
                "--name",
                "Limited",
                "--max-total-cost-usd",
                "10",
                "--max-total-requests",
                "100",
                "--window-mode",
                "sliding",
                "--rpm",
                "10",
                "--max-concurrent",
                "2",
            ],
            view.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys");
        assert_eq!(
            body,
            json!({
                "name": "Limited",
                "enabled": true,
                "maxTotalCostUsd": "10",
                "maxTotalRequests": 100,
                "rateLimit": {"windowMode": "sliding", "rpm": 10, "maxConcurrent": 2},
            })
        );

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "update",
                "key-1",
                "--clear-max-total-cost-usd",
                "--clear-max-total-requests",
                "--clear-rate-limit",
            ],
            view.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/api-keys/key-1");
        assert_eq!(
            body,
            json!({"maxTotalCostUsd": "", "maxTotalRequests": 0, "rateLimit": {}})
        );

        let (_, request) = run_plugin_mock(
            &["api-keys", "limit-status", "key-1"],
            json!({"apiKeyId": "key-1", "configured": false}),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/api-keys/key-1/rate-limit");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["api-keys", "reset-rate-limit", "key-1"],
            json!({"id": "key-1", "reset": true}),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys/key-1/rate-limit/reset");
        assert_eq!(body, json!({}));
    }

    #[test]
    fn api_key_ip_ban_bodies_map_flags_and_reject_invalid_input() {
        assert_eq!(
            api_key_ip_ban_policy_body(
                Some(false),
                Some(5),
                Some(120),
                Some(30),
                Some(false),
                None,
            )
            .unwrap(),
            json!({
                "enabled": false,
                "threshold": 5,
                "windowSecs": 120,
                "banMinutes": 30,
                "exemptLoopback": false,
            })
        );
        assert_eq!(
            api_key_ip_ban_policy_body(None, Some(8), None, None, None, None).unwrap(),
            json!({"threshold": 8})
        );
        // Inline JSON is parsed directly; a file path is still supported.
        assert_eq!(
            api_key_ip_ban_policy_body(
                None,
                None,
                None,
                None,
                None,
                Some(" {\"threshold\": 7, \"banMinutes\": 15} "),
            )
            .unwrap(),
            json!({"threshold": 7, "banMinutes": 15})
        );
        let path = write_temp_json("ip-ban-policy", &json!({"enabled": true}));
        assert_eq!(
            api_key_ip_ban_policy_body(
                None,
                None,
                None,
                None,
                None,
                Some(path.to_str().unwrap()),
            )
            .unwrap(),
            json!({"enabled": true})
        );
        let _ = std::fs::remove_file(&path);
        for invalid in ["not json", "[]", "{\"threshold\": 5"] {
            assert_eq!(
                api_key_ip_ban_policy_body(None, None, None, None, None, Some(invalid))
                    .unwrap_err()
                    .exit_code(),
                2,
                "{invalid}"
            );
        }
        assert_eq!(
            api_key_ip_ban_policy_body(None, None, None, None, None, None)
                .unwrap_err()
                .exit_code(),
            2
        );

        // Ban defaults to 60 minutes; --permanent sends 0.
        assert_eq!(
            api_key_ip_ban_body(" 203.0.113.5 ", None, false, None).unwrap(),
            json!({"ip": "203.0.113.5", "durationMinutes": 60})
        );
        assert_eq!(
            api_key_ip_ban_body("2001:db8::1", Some(45), false, Some(" scanner ")).unwrap(),
            json!({"ip": "2001:db8::1", "durationMinutes": 45, "reason": "scanner"})
        );
        assert_eq!(
            api_key_ip_ban_body("203.0.113.5", None, true, Some("   ")).unwrap(),
            json!({"ip": "203.0.113.5", "durationMinutes": 0})
        );
        assert_eq!(
            api_key_ip_ban_body("", None, false, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            api_key_ip_ban_body("203.0.113.5", Some(30), true, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            api_key_ip_ban_delete_body("  ").unwrap_err().exit_code(),
            2
        );
        assert_eq!(
            api_key_ip_ban_delete_body(" 203.0.113.5 ").unwrap(),
            json!({"ip": "203.0.113.5"})
        );
    }

    #[test]
    fn api_key_ip_ban_requests_send_expected_paths_and_bodies() {
        let list_response = json!({
            "policy": {
                "enabled": true,
                "threshold": 100,
                "windowSecs": 900,
                "banMinutes": 60,
                "exemptLoopback": true,
            },
            "items": [],
        });
        let (value, request) =
            run_plugin_mock(&["api-keys", "ip-bans", "list"], list_response.clone());
        assert_eq!(value, list_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans");
        assert_eq!(body, Value::Null);

        let policy_response = json!({
            "enabled": false,
            "threshold": 5,
            "windowSecs": 120,
            "banMinutes": 30,
            "exemptLoopback": false,
        });
        let (value, request) = run_plugin_mock(
            &[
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
                "false",
                "--yes",
            ],
            policy_response.clone(),
        );
        assert_eq!(value, policy_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans/policy");
        assert_eq!(
            body,
            json!({
                "enabled": false,
                "threshold": 5,
                "windowSecs": 120,
                "banMinutes": 30,
                "exemptLoopback": false,
            })
        );

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "ip-bans",
                "policy",
                "--json-body",
                "{\"threshold\":7}",
            ],
            policy_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans/policy");
        assert_eq!(body, json!({"threshold": 7}));

        let entry_response = json!({
            "ip": "203.0.113.5",
            "source": "manual",
            "scope": "gateway",
            "failureCount": 0,
            "bannedAt": 1760000000,
            "permanent": false,
            "remainingSecs": 3600,
        });
        let (value, request) = run_plugin_mock(
            &["api-keys", "ip-bans", "ban", "203.0.113.5"],
            entry_response.clone(),
        );
        assert_eq!(value, entry_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans");
        assert_eq!(body, json!({"ip": "203.0.113.5", "durationMinutes": 60}));

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "ip-bans",
                "ban",
                "2001:db8::1",
                "--permanent",
                "--reason",
                "scanner",
                "--yes",
            ],
            entry_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans");
        assert_eq!(
            body,
            json!({"ip": "2001:db8::1", "durationMinutes": 0, "reason": "scanner"})
        );

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "ip-bans",
                "ban",
                "203.0.113.5",
                "--duration-minutes",
                "45",
            ],
            entry_response,
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({"ip": "203.0.113.5", "durationMinutes": 45}));

        let (_, request) = run_plugin_mock(
            &["api-keys", "ip-bans", "unban", "203.0.113.5", "--yes"],
            json!({"removed": true, "ip": "203.0.113.5"}),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans");
        assert_eq!(body, json!({"ip": "203.0.113.5"}));

        let (_, request) = run_plugin_mock(
            &["api-keys", "ip-bans", "clear", "--yes"],
            json!({"removed": 2, "all": true}),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/api-keys/ip-bans");
        assert_eq!(body, json!({"all": true}));
    }

    #[test]
    fn api_key_ip_ban_human_output_shows_policy_bans_and_results() {
        let list = json!({
            "policy": {
                "enabled": true,
                "threshold": 100,
                "windowSecs": 900,
                "banMinutes": 60,
                "exemptLoopback": true,
            },
            "items": [
                {
                    "ip": "203.0.113.5",
                    "source": "manual",
                    "scope": "gateway",
                    "reason": "scanner",
                    "failureCount": 0,
                    "bannedAt": 1760000000,
                    "permanent": true,
                },
                {
                    "ip": "198.51.100.7",
                    "source": "gateway_api_key",
                    "scope": "gateway",
                    "failureCount": 101,
                    "bannedAt": 1760000001,
                    "expiresAt": 1760003600,
                    "remainingSecs": 3500,
                    "permanent": false,
                },
            ],
        });
        let lines = format_ip_ban_list(list.as_object().unwrap());
        assert_eq!(
            lines[0],
            "policy:         enabled=yes threshold=100 windowSecs=900 banMinutes=60 exemptLoopback=yes"
        );
        assert_eq!(lines[1], "bans:           2");
        assert_eq!(
            lines[2],
            "203.0.113.5  source=manual  scope=gateway  permanent  reason=scanner"
        );
        assert_eq!(
            lines[3],
            "198.51.100.7  source=gateway_api_key  scope=gateway  remaining=3500s  failures=101"
        );

        let empty = json!({ "policy": list["policy"], "items": [] });
        let lines = format_ip_ban_list(empty.as_object().unwrap());
        assert_eq!(lines[1], "bans:           0");
        assert_eq!(lines[2], "(none)");

        let policy = json!({
            "enabled": false,
            "threshold": 5,
            "windowSecs": 120,
            "banMinutes": 30,
            "exemptLoopback": false,
        });
        assert_eq!(
            format_ip_ban_policy(policy.as_object().unwrap()),
            vec![
                "enabled:        no",
                "threshold:      5",
                "window seconds: 120",
                "ban minutes:    30",
                "exempt loopback: no",
            ]
        );

        let entry = json!({
            "ip": "203.0.113.5",
            "source": "manual",
            "scope": "gateway",
            "reason": "scanner",
            "failureCount": 0,
            "bannedAt": 1760000000,
            "expiresAt": 1760001800,
            "remainingSecs": 1800,
            "permanent": false,
        });
        assert_eq!(
            format_ip_ban_entry(entry.as_object().unwrap()),
            vec![
                "ip:             203.0.113.5",
                "source:         manual",
                "scope:          gateway",
                "permanent:      no",
                "failures:       0",
                "banned at:      1760000000",
                "reason:         scanner",
                "expires at:     1760001800",
                "remaining:      1800s",
            ]
        );

        assert_eq!(
            format_ip_ban_removal(
                json!({"removed": true, "ip": "203.0.113.5"})
                    .as_object()
                    .unwrap()
            ),
            Some(vec![
                "ip:             203.0.113.5".to_string(),
                "removed:        yes".to_string(),
            ])
        );
        assert_eq!(
            format_ip_ban_removal(json!({"removed": 2, "all": true}).as_object().unwrap()),
            Some(vec![
                "all:            yes".to_string(),
                "removed:        2 ban(s)".to_string(),
            ])
        );
        assert_eq!(
            format_ip_ban_removal(json!({"removed": false, "ip": "203.0.113.5"}).as_object().unwrap()),
            Some(vec![
                "ip:             203.0.113.5".to_string(),
                "removed:        no".to_string(),
            ])
        );
    }

    #[test]
    fn api_key_limit_flags_validate_before_connecting() {
        for args in [
            vec!["api-keys", "create", "--name", "x", "--window-mode", "rolling"],
            vec!["api-keys", "create", "--name", "x", "--window-mode", "SLIDING"],
            vec!["api-keys", "update", "key-1", "--window-mode", "Fixed"],
            vec!["api-keys", "update", "key-1", "--window-mode", ""],
            vec!["api-keys", "limit-status", "  "],
            vec!["api-keys", "reset-rate-limit", ""],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("invalid limit flags must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }

        // Valid values pass local validation and only then fail discovery.
        for args in [
            vec!["api-keys", "create", "--name", "x", "--window-mode", "fixed"],
            vec!["api-keys", "create", "--name", "x", "--window-mode", "sliding"],
            vec!["api-keys", "update", "key-1", "--window-mode", "sliding"],
            vec!["api-keys", "update", "key-1", "--clear-rate-limit"],
            vec!["api-keys", "limit-status", "key-1"],
            vec!["api-keys", "reset-rate-limit", "key-1"],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("missing discovery file must fail with Unavailable");
            assert_eq!(error.exit_code(), 3, "{args:?}: {error:?}");
        }
    }

    #[test]
    fn api_key_secret_output_wraps_only_the_human_form() {
        let view = json!({"id": "key-1", "keyPreview": "sk-atb-••••••••abcd"});
        assert_eq!(
            api_key_secret_output(false, view.clone()),
            json!({"apiKey": view, "secretHint": true})
        );
        // `--json` must stay the raw server response.
        assert_eq!(api_key_secret_output(true, view.clone()), view);
    }

    #[test]
    fn api_key_human_output_shows_switch_preview_channels_and_usage() {
        let list = json!({
            "authEnabled": false,
            "allowRemote": false,
            "allowedIps": [],
            "gatewayRunning": true,
            "gatewayListenHost": "127.0.0.1",
            "gatewayListenPort": 37123,
            "lanAddresses": [],
            "items": [
                {
                    "id": "key-1",
                    "name": "Primary",
                    "keyPreview": "sk-atb-••••••••abcd",
                    "enabled": false,
                    "allowedChannelIds": ["channel-a", "channel-b"],
                    "allowedIps": ["192.0.2.0/24"],
                    "usage": {
                        "requestCount": 3,
                        "totalTokens": 135,
                        "totalCostUsd": "0.001200"
                    }
                },
                {
                    "id": "key-2",
                    "name": "",
                    "keyPreview": "sk-atb-••••••••wxyz",
                    "enabled": true,
                    "allowedChannelIds": [],
                    "allowedIps": [],
                    "usage": {
                        "requestCount": 0,
                        "totalTokens": 0,
                        "totalCostUsd": "0.000000"
                    }
                }
            ]
        });
        let lines = format_api_key_list(list.as_object().unwrap());
        assert_eq!(lines[0], "auth enabled:   no");
        assert_eq!(lines[1], "allow remote:   no");
        assert_eq!(lines[2], "gateway:        running  127.0.0.1:37123");
        assert_eq!(lines[3], "allowed ips:    any");
        assert_eq!(lines[4], "lan addresses:  -");
        assert_eq!(
            lines[5],
            "Primary  key-1  sk-atb-••••••••abcd  [disabled]  \
             channels=channel-a, channel-b  tools=none  ips=192.0.2.0/24  \
             requests=3 tokens=135 cost=$0.001200"
        );
        assert_eq!(
            lines[6],
            "key-2  sk-atb-••••••••wxyz  [enabled]  channels=all  tools=all  ips=any  \
             requests=0 tokens=0 cost=$0.000000"
        );

        let empty = json!({
            "authEnabled": true,
            "items": [],
            "allowRemote": true,
            "allowedIps": ["10.0.0.0/8"],
            "gatewayRunning": false,
            "gatewayListenHost": "0.0.0.0",
            "gatewayListenPort": 37123,
            "lanAddresses": ["192.0.2.10"],
        });
        assert_eq!(
            format_api_key_list(empty.as_object().unwrap()),
            vec![
                "auth enabled:   yes".to_string(),
                "allow remote:   yes".to_string(),
                "gateway:        stopped  0.0.0.0:37123".to_string(),
                "allowed ips:    10.0.0.0/8".to_string(),
                "lan addresses:  http://192.0.2.10:37123".to_string(),
                "(none)".to_string(),
            ]
        );

        let detail = json!({
            "id": "key-1",
            "name": "Primary",
            "remark": "note",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "allowedChannelIds": [],
            "allowedIps": ["192.0.2.0/24", "fd00::/8"],
            "createdAt": "2026-12-13T00:00:00+08:00",
            "updatedAt": "2026-12-13T00:00:00+08:00",
            "usage": {
                "requestCount": 3,
                "successCount": 2,
                "inputTokens": 100,
                "outputTokens": 20,
                "cacheReadTokens": 10,
                "cacheCreationTokens": 5,
                "totalTokens": 135,
                "totalCostUsd": "0.001200",
                "lastUsedAt": null
            }
        });
        let lines = format_api_key_detail(detail.as_object().unwrap());
        assert!(lines.contains(&"preview:        sk-atb-••••••••abcd".to_string()));
        assert!(lines.contains(&"enabled:        yes".to_string()));
        assert!(lines.contains(&"channels:       all".to_string()));
        assert!(lines.contains(&"tools:          all".to_string()));
        assert!(lines.contains(
            &"allowed ips:    192.0.2.0/24, fd00::/8".to_string()
        ));
        assert!(lines.contains(&"remark:         note".to_string()));
        assert!(lines
            .contains(&"requests:       3 (2 ok)".to_string()));
        assert!(lines.contains(
            &"tokens:         in=100 out=20 cache-read=10 cache-write=5 total=135".to_string()
        ));
        assert!(lines.contains(&"cost:           $0.001200".to_string()));
        assert!(lines.contains(&"last used:      -".to_string()));
    }

    #[test]
    fn api_key_human_output_renders_channel_and_tool_scopes() {
        for (scope, expected) in [
            (json!("all"), "all"),
            (json!("none"), "none"),
            (json!("selected"), "ch1, ch2"),
        ] {
            let item = json!({
                "id": "key-1",
                "name": "Scoped",
                "keyPreview": "sk-atb-••••••••abcd",
                "enabled": true,
                "channelScope": scope,
                "allowedChannelIds": ["ch1", "ch2"],
                "ips": [],
                "allowedIps": [],
            });
            let line = summarize_api_key(item.as_object().unwrap());
            assert!(
                line.contains(&format!("channels={expected}")),
                "{scope}: {line}"
            );
            let lines = format_api_key_detail(item.as_object().unwrap());
            assert!(
                lines.contains(&format!("channels:       {expected}")),
                "{scope}: {lines:?}"
            );
        }

        for (scope, names, expected) in [
            (Some("all"), json!([]), "all"),
            (Some("none"), json!([]), "none"),
            (Some("selected"), json!(["web_search", "web_fetch"]), "web_search, web_fetch"),
            (None, json!(["web_search"]), "web_search"),
            (None, json!([]), "all"),
        ] {
            let mut item = json!({
                "id": "key-1",
                "name": "Scoped",
                "keyPreview": "sk-atb-••••••••abcd",
                "enabled": true,
                "channelScope": "all",
                "allowedChannelIds": [],
                "allowedIps": [],
            });
            if let Some(scope) = scope {
                item["toolScope"] = json!(scope);
            }
            item["allowedToolNames"] = names.clone();
            let line = summarize_api_key(item.as_object().unwrap());
            assert!(
                line.contains(&format!("channels=all  tools={expected}")),
                "{scope:?}/{names}: {line}"
            );
            let lines = format_api_key_detail(item.as_object().unwrap());
            assert!(
                lines.contains(&format!("tools:          {expected}")),
                "{scope:?}/{names}: {lines:?}"
            );
        }

        // `selected` with an empty list means no channel / tool may be used.
        let empty_selected = json!({
            "id": "key-1",
            "name": "Scoped",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "channelScope": "selected",
            "allowedChannelIds": [],
            "toolScope": "selected",
            "allowedToolNames": [],
            "allowedIps": [],
        });
        let lines = format_api_key_detail(empty_selected.as_object().unwrap());
        assert!(lines.contains(&"channels:       none".to_string()));
        assert!(lines.contains(&"tools:          none".to_string()));

        // A detailed key rendered by `get` / `update` lists both scopes.
        let detail = json!({
            "id": "key-1",
            "name": "search-only",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "channelScope": "none",
            "allowedChannelIds": [],
            "toolScope": "selected",
            "allowedToolNames": ["web_search", "web_fetch"],
            "allowedIps": [],
            "createdAt": "2026-12-13T00:00:00+08:00",
            "updatedAt": "2026-12-13T00:00:00+08:00",
        });
        let lines = format_api_key_detail(detail.as_object().unwrap());
        assert!(lines.contains(&"channels:       none".to_string()), "{lines:?}");
        assert!(
            lines.contains(&"tools:          web_search, web_fetch".to_string()),
            "{lines:?}"
        );
        let index = |needle: &str| lines.iter().position(|line| line == needle).unwrap();
        assert!(index("channels:       none") < index("tools:          web_search, web_fetch"));

        // Legacy responses without `toolScope`: a key restricted to specific
        // channels denied MCP tools unless `channelScope` explicitly says all.
        for (channel_scope, expected) in [
            (None, "none"),
            (Some("selected"), "none"),
            (Some("all"), "all"),
        ] {
            let mut legacy = json!({
                "id": "key-1",
                "name": "Legacy",
                "keyPreview": "sk-atb-••••••••abcd",
                "enabled": true,
                "allowedChannelIds": ["ch-1"],
                "allowedToolNames": [],
                "allowedIps": [],
            });
            if let Some(scope) = channel_scope {
                legacy["channelScope"] = json!(scope);
            }
            let line = summarize_api_key(legacy.as_object().unwrap());
            assert!(
                line.contains(&format!("tools={expected}")),
                "{channel_scope:?}: {line}"
            );
            let lines = format_api_key_detail(legacy.as_object().unwrap());
            assert!(
                lines.contains(&format!("tools:          {expected}")),
                "{channel_scope:?}: {lines:?}"
            );
        }
    }

    #[test]
    fn api_key_usage_output_lists_the_summary_and_breakdowns() {
        let usage = json!({
            "apiKeyId": "key-1",
            "range": "today",
            "summary": {
                "requestCount": 3,
                "successCount": 2,
                "inputTokens": 100,
                "outputTokens": 20,
                "cacheReadTokens": 10,
                "cacheCreationTokens": 5,
                "totalTokens": 135,
                "totalCostUsd": "0.001200",
                "lastUsedAt": "2026-12-13T09:30:00+08:00"
            },
            "byModel": [{
                "id": "gpt-5",
                "label": "gpt-5",
                "requestCount": 2,
                "totalTokens": 120,
                "totalCostUsd": "0.001000"
            }],
            "byChannel": [{
                "id": "channel-a",
                "label": "Channel A",
                "requestCount": 2,
                "totalTokens": 120,
                "totalCostUsd": "0.001000"
            }]
        });
        let lines = format_api_key_usage(usage.as_object().unwrap());
        assert_eq!(lines[0], "key:            key-1");
        assert_eq!(lines[1], "range:          today");
        assert!(lines.contains(&"requests:       3 (2 ok)".to_string()));
        assert!(lines.contains(
            &"tokens:         in=100 out=20 cache-read=10 cache-write=5 total=135".to_string()
        ));
        assert!(lines
            .contains(&"last used:      2026-12-13T09:30:00+08:00".to_string()));
        assert!(lines.contains(&"by model:".to_string()));
        assert!(lines.contains(&"  gpt-5  requests=2 tokens=120 cost=$0.001000".to_string()));
        assert!(lines.contains(&"by channel:".to_string()));
        assert!(lines.contains(&"  Channel A  requests=2 tokens=120 cost=$0.001000".to_string()));
    }

    #[test]
    fn api_key_scope_flags_validate_before_connecting() {
        for args in [
            vec!["api-keys", "create", "--name", "x", "--channel-scope", "selected"],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--channel-scope",
                "all",
                "--channel",
                "ch-a",
            ],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--channel-scope",
                "none",
                "--channel",
                "ch-a",
            ],
            vec!["api-keys", "create", "--name", "x", "--tool-scope", "selected"],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--tool-scope",
                "all",
                "--tool",
                "web_search",
            ],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--tool-scope",
                "none",
                "--tool",
                "web_search",
            ],
            vec!["api-keys", "create", "--name", "x", "--tool", "   "],
            vec!["api-keys", "create", "--name", "x", "--tool", "web_search, "],
            vec![
                "api-keys",
                "update",
                "key-1",
                "--channel-scope",
                "all",
                "--channel",
                "ch-a",
            ],
            vec![
                "api-keys",
                "update",
                "key-1",
                "--channel-scope",
                "none",
                "--channel",
                "ch-a",
            ],
            vec![
                "api-keys",
                "update",
                "key-1",
                "--tool-scope",
                "all",
                "--tool",
                "web_search",
            ],
            vec![
                "api-keys",
                "update",
                "key-1",
                "--tool-scope",
                "none",
                "--tool",
                "web_search",
            ],
            vec!["api-keys", "update", "key-1", "--tool", "  "],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("invalid scope combination must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }

        // Valid combinations pass local validation and only then fail to
        // discover the (deliberately missing) control plane.
        for args in [
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--channel-scope",
                "selected",
                "--channel",
                "ch-a",
            ],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--tool-scope",
                "selected",
                "--tool",
                "web_search",
            ],
            vec![
                "api-keys",
                "create",
                "--name",
                "x",
                "--channel-scope",
                "all",
                "--tool-scope",
                "none",
            ],
            vec!["api-keys", "update", "key-1", "--channel-scope", "selected"],
            vec!["api-keys", "update", "key-1", "--tool-scope", "selected"],
            vec!["api-keys", "update", "key-1", "--channel-scope", "all"],
            vec!["api-keys", "update", "key-1", "--tool", "web_search"],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("missing discovery file must fail with Unavailable");
            assert_eq!(error.exit_code(), 3, "{args:?}: {error:?}");
        }
    }

    #[test]
    fn api_key_create_and_update_requests_send_scope_bodies() {
        let search_only_view = json!({
            "id": "key-9",
            "name": "search-only",
            "keyPrefix": "sk-atb-",
            "keyPreview": "sk-atb-••••••••abcd",
            "enabled": true,
            "channelScope": "none",
            "allowedChannelIds": [],
            "toolScope": "selected",
            "allowedToolNames": ["web_search", "web_fetch"],
            "allowedIps": [],
        });
        let (value, request) = run_plugin_mock(
            &[
                "api-keys",
                "create",
                "--name",
                "search-only",
                "--channel-scope",
                "none",
                "--tool",
                "web_search,web_fetch",
            ],
            search_only_view.clone(),
        );
        assert_eq!(
            value,
            json!({ "apiKey": search_only_view, "secretHint": true })
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys");
        assert_eq!(
            body,
            json!({
                "name": "search-only",
                "channelScope": "none",
                "toolScope": "selected",
                "allowedToolNames": ["web_search", "web_fetch"],
                "enabled": true,
            })
        );

        // `--json` stays the raw server response and sends the same body.
        let (value, request) = run_plugin_mock(
            &[
                "api-keys",
                "create",
                "--json",
                "--name",
                "raw",
                "--channel-scope",
                "all",
                "--tool-scope",
                "none",
            ],
            search_only_view.clone(),
        );
        assert_eq!(value, search_only_view);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/api-keys");
        assert_eq!(
            body,
            json!({
                "name": "raw",
                "channelScope": "all",
                "toolScope": "none",
                "enabled": true,
            })
        );

        // Legacy `--channel` without `--channel-scope` keeps the old body shape.
        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "create",
                "--name",
                "Legacy",
                "--channel",
                "ch-a,ch-b",
            ],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(
            body,
            json!({
                "name": "Legacy",
                "allowedChannelIds": ["ch-a", "ch-b"],
                "enabled": true,
            })
        );

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "create",
                "--name",
                "Scoped",
                "--channel-scope",
                "selected",
                "--channel",
                "ch-a,ch-b",
                "--tool-scope",
                "all",
            ],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(
            body,
            json!({
                "name": "Scoped",
                "channelScope": "selected",
                "allowedChannelIds": ["ch-a", "ch-b"],
                "toolScope": "all",
                "enabled": true,
            })
        );

        let (value, request) = run_plugin_mock(
            &["api-keys", "update", "key-1", "--clear-tools"],
            search_only_view.clone(),
        );
        assert_eq!(value, search_only_view);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/api-keys/key-1");
        assert_eq!(body, json!({"toolScope": "all", "allowedToolNames": []}));

        // Updating only the channel scope never touches the tool restriction.
        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "update",
                "key-1",
                "--channel-scope",
                "selected",
                "--channel",
                "ch-a",
            ],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(
            body,
            json!({"channelScope": "selected", "allowedChannelIds": ["ch-a"]})
        );
        assert!(body.get("toolScope").is_none());
        assert!(body.get("allowedToolNames").is_none());

        // Updating only tools never touches the channel restriction.
        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "update",
                "key-1",
                "--tool",
                "web_search",
                "--tool",
                "web_fetch",
            ],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(
            body,
            json!({"toolScope": "selected", "allowedToolNames": ["web_search", "web_fetch"]})
        );
        assert!(body.get("channelScope").is_none());
        assert!(body.get("allowedChannelIds").is_none());

        // `--clear-channels` keeps its legacy body and leaves tools untouched.
        let (_, request) = run_plugin_mock(
            &["api-keys", "update", "key-1", "--clear-channels"],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({"allowedChannelIds": []}));

        let (_, request) = run_plugin_mock(
            &[
                "api-keys",
                "update",
                "key-1",
                "--channel-scope",
                "none",
                "--tool-scope",
                "none",
            ],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({"channelScope": "none", "toolScope": "none"}));

        let (_, request) = run_plugin_mock(
            &["api-keys", "update", "key-1", "--tool-scope", "selected"],
            search_only_view.clone(),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({"toolScope": "selected"}));

        let (_, request) = run_plugin_mock(
            &["api-keys", "update", "key-1", "--channel", "ch-a"],
            search_only_view,
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({"allowedChannelIds": ["ch-a"]}));
    }

    fn temp_mcp_body(name: &str, value: &Value) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "aitoolbox-{name}-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, value.to_string()).expect("write temp body");
        path
    }

    fn empty_mcp_create_fields() -> McpCreateFields {
        McpCreateFields {
            name: None,
            server_type: None,
            command: None,
            args: Vec::new(),
            url: None,
            tools: Vec::new(),
            description: None,
            tags: Vec::new(),
            timeout: None,
            json_body: None,
            request_timeout: None,
        }
    }

    fn empty_mcp_update_fields() -> McpUpdateFields {
        McpUpdateFields {
            name: None,
            server_type: None,
            command: None,
            args: Vec::new(),
            url: None,
            tools: Vec::new(),
            clear_tools: false,
            description: None,
            tags: Vec::new(),
            clear_tags: false,
            timeout: None,
            clear_timeout: false,
            json_body: None,
            request_timeout: None,
        }
    }

    fn mcp_test_cli(command: Command) -> Cli {
        Cli {
            json: false,
            timeout: 120,
            control_file: Some(std::path::PathBuf::from("/nonexistent/control.json")),
            command,
        }
    }

    #[test]
    fn mcp_create_body_keeps_json_base_and_overrides_fields() {
        let path = temp_mcp_body(
            "mcp-create-body",
            &json!({
                "name": "Base",
                "serverType": "http",
                "serverConfig": {
                    "url": "https://base.test/mcp",
                    "headers": {"Authorization": "Bearer token"},
                    "extra": true
                },
                "enabledTools": ["old_tool"],
                "tags": ["old"]
            }),
        );
        let fields = McpCreateFields {
            name: Some("Named".to_string()),
            server_type: Some("stdio".to_string()),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "demo".to_string()],
            url: Some("https://override.test/mcp".to_string()),
            tools: vec!["codex".to_string()],
            description: Some("desc".to_string()),
            tags: vec!["a".to_string()],
            timeout: Some(20),
            json_body: Some(path.to_string_lossy().to_string()),
            request_timeout: None,
        };
        let body = mcp_create_body(&fields).expect("create body");
        let _ = std::fs::remove_file(&path);

        assert_eq!(body["name"], "Named");
        assert_eq!(body["serverType"], "stdio");
        assert!(!body.as_object().unwrap().contains_key("server_type"));
        assert!(!body.as_object().unwrap().contains_key("server_config"));
        let config = body["serverConfig"].as_object().unwrap();
        assert_eq!(config["command"], "npx");
        assert_eq!(config["args"], json!(["-y", "demo"]));
        assert_eq!(config["url"], "https://override.test/mcp");
        assert_eq!(config["headers"]["Authorization"], "Bearer token");
        assert_eq!(config["extra"], true);
        assert_eq!(body["enabledTools"], json!(["codex"]));
        assert!(!body.as_object().unwrap().contains_key("enabled_tools"));
        assert_eq!(body["description"], "desc");
        assert_eq!(body["tags"], json!(["a"]));
        assert_eq!(body["timeout"], 20);

        // No base: flags create the snake_case config object.
        let mut fields = empty_mcp_create_fields();
        fields.name = Some("Demo".to_string());
        fields.server_type = Some("stdio".to_string());
        fields.command = Some("npx".to_string());
        fields.args = vec!["-y".to_string(), "demo".to_string()];
        let body = mcp_create_body(&fields).expect("create body without base");
        assert_eq!(
            body,
            json!({
                "name": "Demo",
                "server_type": "stdio",
                "server_config": {"command": "npx", "args": ["-y", "demo"]}
            })
        );

        // Whitespace tool values are rejected before reading/connecting.
        let mut fields = empty_mcp_create_fields();
        fields.tools = vec!["   ".to_string()];
        let error = mcp_create_body(&fields).unwrap_err();
        assert!(matches!(error, Failure::Usage(ref message) if message.contains("--tool")));
        assert_eq!(error.exit_code(), 2);

        // A non-object base config with config flags is a usage error.
        let path = temp_mcp_body("mcp-create-bad-config", &json!({"server_config": null}));
        let mut fields = empty_mcp_create_fields();
        fields.command = Some("npx".to_string());
        fields.json_body = Some(path.to_string_lossy().to_string());
        let error = mcp_create_body(&fields).unwrap_err();
        let _ = std::fs::remove_file(&path);
        assert!(matches!(error, Failure::Usage(ref message) if message.contains("server_config")));
    }

    #[test]
    fn mcp_update_body_requires_changes_and_supports_clear_flags() {
        let error = mcp_update_body(&empty_mcp_update_fields()).unwrap_err();
        assert!(matches!(error, Failure::Usage(ref message) if message.contains("at least one")));
        assert_eq!(error.exit_code(), 2);

        // `--json-body` pointing at `{}` is the same guaranteed server-side 400,
        // so it is rejected locally with exit 2 instead of connecting.
        let path = temp_mcp_body("mcp-update-empty-body", &json!({}));
        let mut fields = empty_mcp_update_fields();
        fields.json_body = Some(path.to_string_lossy().to_string());
        let error = mcp_update_body(&fields).unwrap_err();
        let _ = std::fs::remove_file(&path);
        assert!(
            matches!(error, Failure::Usage(ref message) if message.contains("at least one field")),
            "unexpected failure: {error:?}"
        );
        assert_eq!(error.exit_code(), 2);
        assert_eq!(error.code(), "usage_error");

        let path = temp_mcp_body(
            "mcp-update-body",
            &json!({
                "enabledTools": ["old_tool"],
                "tags": ["old"],
                "serverConfig": {"url": "https://base.test/mcp", "env": {"A": "1"}}
            }),
        );
        let fields = McpUpdateFields {
            clear_tools: true,
            description: Some(String::new()),
            tags: vec!["new".to_string()],
            clear_timeout: true,
            url: Some("https://new.test/mcp".to_string()),
            json_body: Some(path.to_string_lossy().to_string()),
            ..empty_mcp_update_fields()
        };
        let body = mcp_update_body(&fields).expect("update body");
        let _ = std::fs::remove_file(&path);
        let object = body.as_object().unwrap();
        assert_eq!(body["enabledTools"], json!([]));
        assert!(!object.contains_key("enabled_tools"));
        assert_eq!(body["description"], "");
        assert_eq!(body["tags"], json!(["new"]));
        assert_eq!(body["timeout"], Value::Null);
        assert_eq!(body["serverConfig"]["url"], "https://new.test/mcp");
        assert_eq!(body["serverConfig"]["env"]["A"], "1");
        assert!(!object.contains_key("server_config"));

        // Explicit --tool overrides the base list, preserving its alias spelling.
        let path = temp_mcp_body(
            "mcp-update-tools",
            &json!({"enabledTools": ["old"], "timeout": 30}),
        );
        let mut fields = empty_mcp_update_fields();
        fields.tools = vec![" codex ".to_string(), "claude_code".to_string()];
        fields.json_body = Some(path.to_string_lossy().to_string());
        let body = mcp_update_body(&fields).expect("update tools body");
        let _ = std::fs::remove_file(&path);
        assert_eq!(body["enabledTools"], json!(["codex", "claude_code"]));
        assert!(!body.as_object().unwrap().contains_key("enabled_tools"));
        assert_eq!(body["timeout"], 30);

        // A bare --json-body counts as a change and passes the base through.
        let path = temp_mcp_body("mcp-update-base-only", &json!({"name": "Renamed"}));
        let mut fields = empty_mcp_update_fields();
        fields.json_body = Some(path.to_string_lossy().to_string());
        let body = mcp_update_body(&fields).expect("base-only update body");
        let _ = std::fs::remove_file(&path);
        assert_eq!(body, json!({"name": "Renamed"}));

        // clear flags without a base create fresh snake_case fields.
        let mut fields = empty_mcp_update_fields();
        fields.clear_tools = true;
        fields.clear_tags = true;
        fields.timeout = Some(15);
        let body = mcp_update_body(&fields).expect("clear flags body");
        assert_eq!(
            body,
            json!({"enabled_tools": [], "tags": [], "timeout": 15})
        );
    }

    #[test]
    fn mcp_routes_validate_ids_and_tools_before_connecting() {
        let cases: Vec<(McpCommand, &str)> = vec![
            (McpCommand::Get { id: "  ".to_string() }, "MCP server ID"),
            (McpCommand::Delete { id: "".to_string() }, "MCP server ID"),
            (McpCommand::Disable { id: "\t".to_string() }, "MCP server ID"),
            (
                McpCommand::Update {
                    id: " ".to_string(),
                    fields: empty_mcp_update_fields(),
                },
                "MCP server ID",
            ),
            (
                McpCommand::EnableTool {
                    id: "srv-1".to_string(),
                    tool: "  ".to_string(),
                },
                "--tool",
            ),
            (
                McpCommand::DisableTool {
                    id: "srv-1".to_string(),
                    tool: "".to_string(),
                },
                "--tool",
            ),
            (
                McpCommand::Enable {
                    id: "srv-1".to_string(),
                    restore_previous: false,
                    tool: vec![" ".to_string()],
                },
                "--tool",
            ),
            (
                McpCommand::Sync {
                    tool: Some("  ".to_string()),
                },
                "--tool",
            ),
            (
                McpCommand::Import {
                    tool: " ".to_string(),
                    target_tool: Vec::new(),
                    no_follow_cc_switch_marks: false,
                },
                "--tool",
            ),
            (
                McpCommand::Import {
                    tool: "codex".to_string(),
                    target_tool: vec!["".to_string()],
                    no_follow_cc_switch_marks: false,
                },
                "--target-tool",
            ),
        ];
        for (command, needle) in cases {
            let cli = mcp_test_cli(Command::Mcp {
                command: command.clone(),
            });
            let error = run_mcp(&cli, &command).expect_err("usage error expected");
            assert!(
                matches!(error, Failure::Usage(ref message) if message.contains(needle)),
                "command={command:?} error={error:?}"
            );
            assert_eq!(error.exit_code(), 2);
            assert_eq!(error.code(), "usage_error");
        }

        let cli = mcp_test_cli(Command::Mcp {
            command: McpCommand::Update {
                id: "srv-1".to_string(),
                fields: empty_mcp_update_fields(),
            },
        });
        let error = run_mcp(
            &cli,
            &McpCommand::Update {
                id: "srv-1".to_string(),
                fields: empty_mcp_update_fields(),
            },
        )
        .expect_err("bare update must be a usage error");
        assert!(matches!(error, Failure::Usage(ref message) if message.contains("at least one")));
    }

    #[test]
    fn mcp_paths_percent_encode_ids_and_tool_keys() {
        assert_eq!(
            mcp_server_path("srv:1/a b"),
            "/v1/mcp/servers/srv%3A1%2Fa%20b"
        );
        assert_eq!(
            mcp_server_action_path("srv:1", "enable"),
            "/v1/mcp/servers/srv%3A1/enable"
        );
        assert_eq!(
            mcp_server_tool_path("srv:1", "plugin::x/y"),
            "/v1/mcp/servers/srv%3A1/tools/plugin%3A%3Ax%2Fy"
        );
    }

    #[test]
    fn mcp_timeout_has_a_180_second_floor_for_scan_sync_and_import() {
        assert_eq!(mcp_command_timeout(&McpCommand::List, 120), 120);
        assert_eq!(mcp_command_timeout(&McpCommand::Scan, 120), 180);
        assert_eq!(
            mcp_command_timeout(&McpCommand::Sync { tool: None }, 120),
            180
        );
        assert_eq!(
            mcp_command_timeout(
                &McpCommand::Import {
                    tool: "codex".to_string(),
                    target_tool: Vec::new(),
                    no_follow_cc_switch_marks: false,
                },
                120,
            ),
            180
        );
        assert_eq!(mcp_command_timeout(&McpCommand::Scan, 900), 900);
    }

    #[test]
    fn summarize_item_formats_mcp_servers_tools_and_sync_results() {
        let server = json!({
            "id": "srv-1",
            "name": "Demo",
            "server_type": "stdio",
            "server_config": {"command": "npx", "env": {"SECRET": "hidden"}},
            "enabled_tools": ["codex", "claude_code"],
            "management_enabled": true,
            "sync_details": []
        });
        assert_eq!(
            summarize_item(&server),
            "srv-1  Demo  type=stdio  tools=codex,claude_code"
        );

        let disabled = json!({
            "id": "srv-2",
            "name": "Broken",
            "server_type": "http",
            "server_config": {"url": "https://example.test/mcp"},
            "enabled_tools": [],
            "management_enabled": false,
            "sync_details": [
                {"tool": "codex", "status": "error", "synced_at": null, "error_message": "boom"},
                {"tool": "claude_code", "status": "error", "synced_at": null, "error_message": "boom"},
                {"tool": "kimi", "status": "ok", "synced_at": 1, "error_message": null}
            ]
        });
        assert_eq!(
            summarize_item(&disabled),
            "srv-2  Broken  type=http  tools=-  [disabled]  errors=2"
        );

        let tool = json!({
            "key": "codex",
            "display_name": "Codex",
            "installed": true,
            "supports_mcp": true,
            "mcp_config_path": "/tmp/codex/config.toml"
        });
        assert_eq!(
            summarize_item(&tool),
            "codex  Codex  [installed]  /tmp/codex/config.toml"
        );
        let missing = json!({
            "key": "custom_tool",
            "display_name": "Custom Tool",
            "installed": false,
            "supports_mcp": true,
            "mcp_config_path": null
        });
        assert_eq!(
            summarize_item(&missing),
            "custom_tool  Custom Tool  [not-installed]  -"
        );

        let ok = json!({
            "tool": "codex",
            "success": true,
            "error_message": null,
            "server_id": "srv-1",
            "server_name": "Demo"
        });
        assert_eq!(summarize_item(&ok), "Demo  codex  ok");
        let legacy = json!({"tool": "codex", "success": true, "error_message": null});
        assert_eq!(summarize_item(&legacy), "codex  ok");
        let failed = json!({
            "tool": "codex",
            "success": false,
            "error_message": "disk full",
            "server_name": "Demo"
        });
        assert_eq!(summarize_item(&failed), "Demo  codex  error  disk full");
    }

    #[test]
    fn format_mcp_server_detail_and_enable_result() {
        let server = json!({
            "id": "srv-1",
            "name": "Demo",
            "server_type": "stdio",
            "server_config": {"command": "npx-secret-command"},
            "enabled_tools": ["codex"],
            "management_enabled": true,
            "timeout": 30,
            "sync_details": [
                {"tool": "codex", "status": "ok", "synced_at": 1, "error_message": null},
                {"tool": "claude_code", "status": "error", "synced_at": null, "error_message": "disk full"}
            ]
        });
        let lines = format_mcp_server_detail(server.as_object().unwrap());
        assert_eq!(
            lines,
            vec![
                "id:             srv-1",
                "name:           Demo",
                "type:           stdio",
                "enabled:        yes",
                "tools:          codex",
                "timeout:        30",
                "sync:",
                "  codex  ok",
                "  claude_code  error  disk full",
            ]
        );
        assert!(!lines.join("\n").contains("npx-secret-command"));

        let minimal = json!({
            "id": "srv-2",
            "name": "Minimal",
            "server_type": "http",
            "server_config": {"url": "https://example.test/mcp"},
            "enabled_tools": [],
            "management_enabled": false,
            "timeout": null,
            "sync_details": []
        });
        let lines = format_mcp_server_detail(minimal.as_object().unwrap());
        assert_eq!(
            lines,
            vec![
                "id:             srv-2",
                "name:           Minimal",
                "type:           http",
                "enabled:        no",
                "tools:          -",
                "sync:",
                "  (none)",
            ]
        );

        let enable = json!({
            "server": server,
            "previousTools": ["codex", "claude_code"],
            "syncResults": [{
                "tool": "codex",
                "success": true,
                "error_message": null,
                "server_id": "srv-1",
                "server_name": "Demo"
            }]
        });
        let lines = format_mcp_enable_result(enable.as_object().unwrap());
        assert!(lines.contains(&"id:             srv-1".to_string()));
        assert!(lines.contains(&"previous tools: codex,claude_code".to_string()));
        assert!(lines.contains(&"sync results:".to_string()));
        assert!(lines.contains(&"  Demo  codex  ok".to_string()));
    }

    #[test]
    fn format_mcp_sync_scan_and_import_results() {
        let sync = json!({
            "tool": "codex",
            "results": [
                {"tool": "codex", "success": true, "error_message": null, "server_name": "Demo"},
                {"tool": "codex", "success": false, "error_message": "boom", "server_name": "Other"},
                {"tool": "codex", "success": true, "error_message": null}
            ]
        });
        assert_eq!(
            format_mcp_sync_response(sync.as_object().unwrap()),
            vec![
                "tool:           codex",
                "results:",
                "  Demo  codex  ok",
                "  Other  codex  error  boom",
                "  codex  ok",
            ]
        );
        let sync_all = json!({"tool": null, "results": []});
        assert_eq!(
            format_mcp_sync_response(sync_all.as_object().unwrap()),
            vec!["results:", "  (none)"]
        );

        let scan = json!({
            "total_tools_scanned": 3,
            "total_servers_found": 2,
            "servers": [
                {"name": "Demo", "tool_key": "codex", "tool_name": "Codex", "server_type": "stdio", "server_config": {"command": "npx"}},
                {"name": "Remote", "tool_key": "claude_code", "tool_name": "Claude Code", "server_type": "http", "server_config": {"url": "https://x"}}
            ]
        });
        assert_eq!(
            format_mcp_scan_result(scan.as_object().unwrap()),
            vec![
                "tools scanned:  3",
                "servers found:  2",
                "servers:",
                "  codex  Demo  type=stdio",
                "  claude_code  Remote  type=http",
            ]
        );
        let empty_scan = json!({
            "total_tools_scanned": 0,
            "total_servers_found": 0,
            "servers": []
        });
        assert_eq!(
            format_mcp_scan_result(empty_scan.as_object().unwrap()),
            vec![
                "tools scanned:  0",
                "servers found:  0",
                "servers:        (none)",
            ]
        );

        let imported = json!({
            "servers_imported": 2,
            "servers_skipped": 1,
            "servers_duplicated": ["Demo (2)", "Other (2)"],
            "errors": ["bad entry", "missing url"]
        });
        assert_eq!(
            format_mcp_import_result(imported.as_object().unwrap()),
            vec![
                "imported:       2",
                "skipped:        1",
                "duplicated:     Demo (2), Other (2)",
                "errors:         bad entry; missing url",
            ]
        );
        let clean = json!({
            "servers_imported": 0,
            "servers_skipped": 0,
            "servers_duplicated": [],
            "errors": []
        });
        assert_eq!(
            format_mcp_import_result(clean.as_object().unwrap()),
            vec![
                "imported:       0",
                "skipped:        0",
                "duplicated:     -",
                "errors:         -",
            ]
        );
    }

    fn spawn_mock_control_api(response: Value) -> (u16, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = response.to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut raw = Vec::new();
            let mut buffer = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                if header_end.is_none() {
                    if let Some(index) =
                        raw.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        header_end = Some(index + 4);
                        let head = String::from_utf8_lossy(&raw[..index]);
                        for line in head.lines() {
                            if let Some((name, value)) = line.split_once(':') {
                                if name.eq_ignore_ascii_case("content-length") {
                                    content_length = value.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_length {
                        break;
                    }
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&raw).to_string()
        });
        (port, handle)
    }

    fn write_mock_discovery(port: u16) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aitoolbox-plugin-mock-{}-{}.json",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let discovery = json!({
            "version": 1,
            "pid": 1,
            "url": format!("http://127.0.0.1:{port}"),
            "token": "test-token",
        });
        std::fs::write(&path, discovery.to_string()).unwrap();
        path
    }

    fn run_plugin_mock(args: &[&str], response: Value) -> (Value, String) {
        let (port, handle) = spawn_mock_control_api(response);
        let path = write_mock_discovery(port);
        let mut cli = Cli::try_parse_from(
            std::iter::once("aitoolbox")
                .chain(["plugin"].iter().copied())
                .chain(args.iter().copied()),
        )
        .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
        cli.control_file = Some(path.clone());
        let Command::Plugin { command } = &cli.command else {
            panic!("expected plugin command");
        };
        let result = run_plugin(&cli, command);
        let request = handle.join().unwrap();
        let _ = std::fs::remove_file(&path);
        (result.unwrap_or_else(|error| panic!("{args:?} failed: {error:?}")), request)
    }

    fn parse_mock_request(request: &str) -> (&str, String, Value) {
        let request_line = request.split("\r\n").next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let path = parts.next().unwrap_or_default().to_string();
        let body = request
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or("");
        let body = if body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body)
                .unwrap_or_else(|error| panic!("invalid request body {body:?}: {error}"))
        };
        (method, path, body)
    }

    fn write_temp_json(label: &str, value: &Value) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "aitoolbox-cli-{label}-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, value.to_string()).unwrap();
        path
    }

    #[test]
    fn plugin_search_read_requests_use_expected_methods_paths_and_bodies() {
        let list_response = json!({
            "sources": [],
            "cacheEntries": 0,
            "endpointUrl": "http://127.0.0.1:37123/mcp/plugins",
            "gatewayRunning": true,
            "mcpServerId": "mcp-1",
            "mcpSynced": true,
        });
        let (value, request) = run_plugin_mock(&["search", "list"], list_response.clone());
        assert_eq!(value, list_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/search");
        assert_eq!(body, Value::Null);

        let config_response = json!({
            "defaultMode": "balanced",
            "defaultLimit": 20,
            "fastLimit": 10,
            "fastTimeoutSecs": 5,
            "cacheEnabled": true,
            "cacheTtlSecs": 300,
            "cacheMaxEntries": 500,
            "mcpMaxResponseChars": 50000,
            "mcpMaxContentChars": 1500,
            "mcpMaxFetchContentChars": 10000,
            "mcpMaxQueries": 3,
            "mcpDefaultLimit": 8,
            "fetchOrder": [],
            "sources": [],
        });
        let (value, request) = run_plugin_mock(&["search", "config"], config_response.clone());
        assert_eq!(value, config_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/search/config");
        assert_eq!(body, Value::Null);

        let (value, request) =
            run_plugin_mock(&["search", "clear-cache"], json!({ "cleared": 3 }));
        assert_eq!(value, json!({ "cleared": 3 }));
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/search/cache");
        assert_eq!(body, json!({}));

        let query_response = json!({ "mode": "fast", "queries": [], "elapsedMs": 12 });
        let (value, request) = run_plugin_mock(
            &[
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
            ],
            query_response.clone(),
        );
        assert_eq!(value, query_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/search/query");
        assert_eq!(
            body,
            json!({
                "queries": ["rust", "tauri"],
                "mode": "fast",
                "channels": ["firecrawl", "tavily"],
                "limit": 5,
                "noCache": true,
            })
        );

        let (_, request) = run_plugin_mock(&["search", "query", "rust"], json!({}));
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({ "queries": ["rust"] }));

        let fetch_response = json!({
            "pages": [],
            "elapsedMs": 15,
            "truncated": false,
            "omittedPages": 0,
        });
        let (value, request) = run_plugin_mock(
            &[
                "search",
                "fetch",
                "https://a.test",
                "https://b.test",
                "--channel",
                "firecrawl",
            ],
            fetch_response.clone(),
        );
        assert_eq!(value, fetch_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/search/fetch");
        assert_eq!(
            body,
            json!({
                "urls": ["https://a.test", "https://b.test"],
                "channels": ["firecrawl"],
            })
        );

        let (_, request) = run_plugin_mock(&["search", "fetch", "https://a.test"], json!({}));
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({ "urls": ["https://a.test"] }));
    }

    #[test]
    fn plugin_search_config_and_source_requests_build_partial_camel_case_bodies() {
        let (_, request) = run_plugin_mock(
            &[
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
            ],
            json!({ "defaultMode": "full" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/search/config");
        assert_eq!(
            body,
            json!({
                "defaultMode": "full",
                "defaultLimit": 15,
                "fastLimit": 5,
                "fastTimeoutSecs": 8,
                "cacheEnabled": false,
                "cacheTtlSecs": 120,
                "cacheMaxEntries": 250,
                "mcpMaxResponseChars": 40000,
                "mcpMaxContentChars": 1200,
                "mcpMaxFetchContentChars": 8000,
                "mcpMaxQueries": 4,
                "mcpDefaultLimit": 6,
                "fetchOrder": ["a:one", "b:two"],
            })
        );

        let (_, request) = run_plugin_mock(
            &["search", "config", "--clear-fetch-order"],
            json!({ "defaultMode": "balanced" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/search/config");
        assert_eq!(body, json!({ "fetchOrder": [] }));

        let config_path = write_temp_json("search-config-body", &json!({ "defaultLimit": 9 }));
        let (_, request) = run_plugin_mock(
            &[
                "search",
                "config",
                "--json-body",
                config_path.to_str().unwrap(),
            ],
            json!({ "defaultLimit": 9 }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/search/config");
        assert_eq!(body, json!({ "defaultLimit": 9 }));
        std::fs::remove_file(&config_path).ok();

        let (_, request) = run_plugin_mock(
            &[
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
                "full",
            ],
            json!({ "sourceKey": "builtin:search-x:firecrawl" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(
            path,
            "/v1/plugins/search/sources/builtin%3Asearch-x%3Afirecrawl"
        );
        assert_eq!(
            body,
            json!({
                "enabled": false,
                "fallbackOnly": true,
                "order": 2,
                "timeoutSecs": 30,
                "modes": ["fast", "full"],
            })
        );

        let (_, request) = run_plugin_mock(
            &["search", "source", "demo:search", "--clear-modes"],
            json!({ "sourceKey": "demo:search" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/search/sources/demo%3Asearch");
        assert_eq!(body, json!({ "modes": [] }));

        let source_path = write_temp_json("search-source-body", &json!({ "enabled": true }));
        let (_, request) = run_plugin_mock(
            &[
                "search",
                "source",
                "demo:search",
                "--json-body",
                source_path.to_str().unwrap(),
            ],
            json!({ "sourceKey": "demo:search" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/search/sources/demo%3Asearch");
        assert_eq!(body, json!({ "enabled": true }));
        std::fs::remove_file(&source_path).ok();
    }

    #[test]
    fn plugin_provider_account_and_sort_requests_use_expected_routes() {
        let (_, request) = run_plugin_mock(
            &[
                "provider-account-strategy",
                "demo id",
                "--strategy",
                "round_robin_on_success",
            ],
            json!({ "provider": "demo id", "strategy": "round_robin_on_success" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo%20id/account-strategy");
        assert_eq!(body, json!({ "strategy": "round_robin_on_success" }));

        let (_, request) = run_plugin_mock(
            &[
                "provider-proxy",
                "demo",
                "--mode",
                "profile",
                "--proxy-id",
                "corp",
            ],
            json!({ "provider": "demo", "proxy": { "mode": "profile", "proxyId": "corp" } }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/proxy");
        assert_eq!(body, json!({ "mode": "profile", "proxyId": "corp" }));

        let (_, request) = run_plugin_mock(
            &["provider-proxy", "demo", "--mode", "direct"],
            json!({ "provider": "demo", "proxy": null }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/proxy");
        assert_eq!(body, json!({ "mode": "direct" }));
        assert!(body.get("proxyId").is_none());

        let overrides_path = write_temp_json(
            "provider-overrides",
            &json!({
                "headerOverrides": [
                    {"op": "set", "name": "X-Test", "value": "on"}
                ],
                "bodyOverrides": [
                    {"op": "set", "path": "metadata.tier", "value": "gold"}
                ]
            }),
        );
        let (_, request) = run_plugin_mock(
            &[
                "provider-overrides",
                "demo id",
                "--json-body",
                overrides_path.to_str().unwrap(),
            ],
            json!({ "provider": "demo id", "headerOverrides": [], "bodyOverrides": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo%20id/overrides");
        assert_eq!(
            body,
            json!({
                "headerOverrides": [
                    {"op": "set", "name": "X-Test", "value": "on"}
                ],
                "bodyOverrides": [
                    {"op": "set", "path": "metadata.tier", "value": "gold"}
                ]
            })
        );
        std::fs::remove_file(&overrides_path).ok();

        let (_, request) = run_plugin_mock(
            &["provider-overrides", "demo", "--clear"],
            json!({ "provider": "demo", "headerOverrides": [], "bodyOverrides": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/overrides");
        assert_eq!(
            body,
            json!({ "headerOverrides": [], "bodyOverrides": [] })
        );

        let transform_path = write_temp_json(
            "provider-transform-options",
            &json!({ "forceArrayInputs": true }),
        );
        let (_, request) = run_plugin_mock(
            &[
                "provider-transform-options",
                "demo",
                "--json-body",
                transform_path.to_str().unwrap(),
            ],
            json!({
                "provider": "demo",
                "transformOptions": {
                    "forceArrayInstructions": false,
                    "forceArrayInputs": true,
                    "forceArrayStop": false,
                    "replaceDeveloperRoleWithSystem": false,
                    "reasoningEffortMapping": []
                }
            }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/transform-options");
        assert_eq!(body, json!({ "forceArrayInputs": true }));
        std::fs::remove_file(&transform_path).ok();

        let (_, request) = run_plugin_mock(
            &["provider-transform-options", "demo", "--clear"],
            json!({ "provider": "demo", "transformOptions": {} }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/transform-options");
        assert_eq!(body, json!({}));

        let (_, request) = run_plugin_mock(
            &[
                "account-proxy",
                "demo",
                "--account",
                "alice",
                "--mode",
                "profile",
                "--proxy-id",
                "corp",
            ],
            json!({ "provider": "demo", "account": "alice", "proxy": { "mode": "profile", "proxyId": "corp" } }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/accounts/proxy");
        assert_eq!(
            body,
            json!({
                "provider": "demo",
                "account": "alice",
                "mode": "profile",
                "proxyId": "corp",
            })
        );

        let account_meta = json!({
            "id": "alice",
            "pluginId": "demo",
            "providerId": "demo",
            "displayName": "Alice",
            "enabled": true,
            "sortIndex": 0,
        });
        let (value, request) = run_plugin_mock(
            &[
                "account-enable",
                "alice",
                "--plugin-id",
                "demo",
                "--provider",
                "demo",
                "--display-name",
                "Alice",
            ],
            account_meta.clone(),
        );
        assert_eq!(value, account_meta);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/accounts/enabled");
        assert_eq!(
            body,
            json!({
                "account": "alice",
                "pluginId": "demo",
                "enabled": true,
                "provider": "demo",
                "displayName": "Alice",
            })
        );

        let (_, request) = run_plugin_mock(
            &["account-disable", "alice", "--plugin-id", "demo"],
            json!({ "id": "alice" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/accounts/enabled");
        assert_eq!(
            body,
            json!({ "account": "alice", "pluginId": "demo", "enabled": false })
        );
        assert!(body.get("provider").is_none());
        assert!(body.get("displayName").is_none());

        let (_, request) = run_plugin_mock(
            &[
                "account-reorder",
                "demo",
                "--plugin-id",
                "demo",
                " alice ",
                "bob",
            ],
            json!([]),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/providers/demo/accounts/order");
        assert_eq!(
            body,
            json!({ "pluginId": "demo", "accountKeys": ["alice", "bob"] })
        );

        let (_, request) = run_plugin_mock(
            &[
                "channel-sort",
                "--mode",
                "custom",
                "--order",
                "b",
                "--order",
                "a",
            ],
            json!({ "sortMode": "custom", "order": ["b", "a"] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/channel-sort");
        assert_eq!(body, json!({ "sortMode": "custom", "order": ["b", "a"] }));

        let (_, request) = run_plugin_mock(
            &["channel-sort", "--clear-order"],
            json!({ "sortMode": "custom", "order": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/channel-sort");
        assert_eq!(body, json!({ "order": [] }));

        let (_, request) = run_plugin_mock(
            &["page-sort", "--mode", "name_asc"],
            json!({ "sortMode": "name_asc", "order": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/page-sort");
        assert_eq!(body, json!({ "sortMode": "name_asc" }));

        let (_, request) = run_plugin_mock(
            &["page-sort", "--order", "pages/home", "--order", "pages/tools"],
            json!({ "sortMode": "custom", "order": ["pages/home", "pages/tools"] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/page-sort");
        assert_eq!(
            body,
            json!({ "order": ["pages/home", "pages/tools"] })
        );
    }

    #[test]
    fn plugin_search_and_ops_body_builders_validate_locally() {
        assert_eq!(
            search_config_patch(&PluginSearchConfigFields::default()).unwrap(),
            None
        );

        let fields = PluginSearchConfigFields {
            default_mode: Some("full".to_string()),
            default_limit: Some(15),
            fast_limit: Some(5),
            fast_timeout_secs: Some(8),
            cache_enabled: Some(false),
            cache_ttl_secs: Some(120),
            cache_max_entries: Some(250),
            mcp_max_response_chars: Some(40_000),
            mcp_max_content_chars: Some(1200),
            mcp_max_fetch_content_chars: Some(8000),
            mcp_max_queries: Some(4),
            mcp_default_limit: Some(6),
            fetch_order: vec!["a:one".to_string(), "b:two".to_string()],
            clear_fetch_order: false,
            json_body: None,
        };
        assert_eq!(
            search_config_patch(&fields).unwrap().unwrap(),
            json!({
                "defaultMode": "full",
                "defaultLimit": 15,
                "fastLimit": 5,
                "fastTimeoutSecs": 8,
                "cacheEnabled": false,
                "cacheTtlSecs": 120,
                "cacheMaxEntries": 250,
                "mcpMaxResponseChars": 40000,
                "mcpMaxContentChars": 1200,
                "mcpMaxFetchContentChars": 8000,
                "mcpMaxQueries": 4,
                "mcpDefaultLimit": 6,
                "fetchOrder": ["a:one", "b:two"],
            })
        );

        let clear_fields = PluginSearchConfigFields {
            clear_fetch_order: true,
            ..PluginSearchConfigFields::default()
        };
        assert_eq!(
            search_config_patch(&clear_fields).unwrap().unwrap(),
            json!({ "fetchOrder": [] })
        );

        let bad_path = write_temp_json("bad-search-body", &json!([]));
        let json_body = bad_path.to_str().unwrap().to_string();
        let error = search_config_patch(&PluginSearchConfigFields {
            json_body: Some(json_body.clone()),
            ..PluginSearchConfigFields::default()
        })
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error = search_config_patch(&PluginSearchConfigFields {
            json_body: Some("aitoolbox-missing-search-body.json".to_string()),
            ..PluginSearchConfigFields::default()
        })
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
        std::fs::remove_file(&bad_path).ok();

        assert_eq!(
            search_source_patch(
                Some(false),
                Some(true),
                Some(2),
                Some(30),
                &["fast".to_string(), "full".to_string()],
                false,
                None,
            )
            .unwrap(),
            json!({
                "enabled": false,
                "fallbackOnly": true,
                "order": 2,
                "timeoutSecs": 30,
                "modes": ["fast", "full"],
            })
        );
        assert_eq!(
            search_source_patch(None, None, None, None, &[], true, None).unwrap(),
            json!({ "modes": [] })
        );
        assert!(matches!(
            search_source_patch(None, None, None, None, &[], false, None),
            Err(Failure::Usage(_))
        ));

        assert_eq!(
            search_query_body(
                &[" rust ".to_string(), "tauri".to_string()],
                Some("fast"),
                &[" firecrawl ".to_string()],
                Some(5),
                true,
            )
            .unwrap(),
            json!({
                "queries": ["rust", "tauri"],
                "mode": "fast",
                "channels": ["firecrawl"],
                "limit": 5,
                "noCache": true,
            })
        );
        assert_eq!(
            search_query_body(&["rust".to_string()], None, &[], None, false).unwrap(),
            json!({ "queries": ["rust"] })
        );
        for (queries, mode, channels) in [
            (vec!["  ".to_string()], None, vec![]),
            (vec!["rust".to_string()], Some(" "), vec![]),
            (vec!["rust".to_string()], None, vec![" ".to_string()]),
        ] {
            assert!(matches!(
                search_query_body(&queries, mode, &channels, None, false),
                Err(Failure::Usage(_))
            ));
        }

        assert_eq!(
            search_fetch_body(&[" https://a.test ".to_string()], &["firecrawl".to_string()])
                .unwrap(),
            json!({ "urls": ["https://a.test"], "channels": ["firecrawl"] })
        );
        assert_eq!(
            search_fetch_body(&["https://a.test".to_string()], &[]).unwrap(),
            json!({ "urls": ["https://a.test"] })
        );
        assert!(matches!(
            search_fetch_body(&[" ".to_string()], &[]),
            Err(Failure::Usage(_))
        ));
        assert!(matches!(
            search_fetch_body(&["https://a.test".to_string()], &[" ".to_string()]),
            Err(Failure::Usage(_))
        ));

        assert_eq!(
            plugin_proxy_body("profile", Some("corp")).unwrap(),
            json!({ "mode": "profile", "proxyId": "corp" })
        );
        assert_eq!(
            plugin_proxy_body("direct", None).unwrap(),
            json!({ "mode": "direct" })
        );
        assert!(matches!(
            plugin_proxy_body("  ", None),
            Err(Failure::Usage(_))
        ));

        assert_eq!(
            plugin_account_enabled_body(" alice ", " demo ", true, Some("demo"), Some("Alice"))
                .unwrap(),
            json!({
                "account": "alice",
                "pluginId": "demo",
                "enabled": true,
                "provider": "demo",
                "displayName": "Alice",
            })
        );
        assert_eq!(
            plugin_account_enabled_body("alice", "demo", false, None, None).unwrap(),
            json!({ "account": "alice", "pluginId": "demo", "enabled": false })
        );
        assert!(matches!(
            plugin_account_enabled_body(" ", "demo", true, None, None),
            Err(Failure::Usage(_))
        ));
        assert!(matches!(
            plugin_account_enabled_body("alice", " ", true, None, None),
            Err(Failure::Usage(_))
        ));

        assert_eq!(
            plugin_sort_body(
                Some("custom"),
                &["b".to_string(), "a".to_string()],
                false,
                "channel-sort"
            )
            .unwrap(),
            json!({ "sortMode": "custom", "order": ["b", "a"] })
        );
        assert_eq!(
            plugin_sort_body(None, &[], true, "page-sort").unwrap(),
            json!({ "order": [] })
        );
        assert!(matches!(
            plugin_sort_body(None, &[], false, "page-sort"),
            Err(Failure::Usage(_))
        ));
        assert!(matches!(
            plugin_sort_body(Some(" "), &[], false, "page-sort"),
            Err(Failure::Usage(_))
        ));
    }

    #[test]
    fn plugin_search_and_ops_reject_blank_positionals_before_connecting() {
        for args in [
            vec!["search", "source", "   ", "--enabled", "true"],
            vec!["search", "query", "   "],
            vec!["search", "fetch", "   "],
            vec![
                "provider-account-strategy",
                "  ",
                "--strategy",
                "sticky",
            ],
            vec!["provider-proxy", " ", "--mode", "direct"],
            vec!["provider-overrides", " ", "--clear"],
            vec!["provider-transform-options", " ", "--clear"],
            vec![
                "account-proxy",
                "demo",
                "--account",
                " ",
                "--mode",
                "direct",
            ],
            vec!["account-enable", "  ", "--plugin-id", "demo"],
            vec!["account-disable", "acct", "--plugin-id", "  "],
            vec!["account-reorder", "  ", "--plugin-id", "demo", "a"],
            vec!["account-reorder", "demo", "--plugin-id", "demo", " "],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("blank positional argument must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }
    }

    #[test]
    fn plugin_market_rejects_blank_filters_before_connecting() {
        for args in [
            vec!["market", "--market-id", "   "],
            vec!["market", "--search", " "],
            vec!["market", "--kind", "  "],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("blank market filter must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }
    }

    #[test]
    fn plugin_market_path_encodes_documented_filters() {
        assert_eq!(plugin_market_path(None, None, None), "/v1/plugins/market");
        assert_eq!(
            plugin_market_path(Some("  "), Some(""), Some(" ")),
            "/v1/plugins/market"
        );
        assert_eq!(
            plugin_market_path(
                Some(" magpie community "),
                Some(" new api "),
                Some("extension")
            ),
            "/v1/plugins/market?marketId=magpie%20community&search=new%20api&kind=extension"
        );
    }

    #[test]
    fn plugin_market_http_request_uses_get_with_encoded_query() {
        let response = json!({ "listings": [] });
        let (value, request) = run_plugin_mock(
            &[
                "market",
                "--market-id",
                "magpie community",
                "--search",
                "new api",
                "--kind",
                "extension",
            ],
            response.clone(),
        );
        assert_eq!(value, response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(
            path,
            "/v1/plugins/market?marketId=magpie%20community&search=new%20api&kind=extension"
        );
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(&["market"], json!({ "listings": [] }));
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/market");
        assert_eq!(body, Value::Null);
    }

    #[test]
    fn plugin_ops_human_output_formats_market_listings() {
        let response = json!({
            "listings": [
                {
                    "package": "builtin:search-x",
                    "name": "SearchX",
                    "kind": "provider",
                    "installed": false,
                    "latestVersion": "1.0.0",
                    "installSpec": "builtin:search-x",
                    "summary": {
                        "zh": "内置多渠道聚合搜索与网页抓取插件",
                        "en": "Built-in multi-channel web search & page fetch plugin"
                    }
                },
                {
                    "package": "@acme/plugin",
                    "name": "Acme Plugin",
                    "kind": "extension",
                    "installed": true,
                    "latestVersion": null,
                    "installSpec": "github:acme/plugin",
                    "summary": { "en": "English-only summary" }
                },
                {
                    "package": "",
                    "name": "Fallback Page",
                    "kind": "page",
                    "installed": false,
                    "installSpec": "github:acme/fallback-page",
                    "description": "Plain description"
                }
            ]
        });
        assert_eq!(
            format_plugin_ops_human(response.as_object().unwrap()).unwrap(),
            vec![
                "builtin:search-x  provider  SearchX  [available]  latest=1.0.0  内置多渠道聚合搜索与网页抓取插件",
                "@acme/plugin  extension  Acme Plugin  [installed]  latest=-  English-only summary",
                "github:acme/fallback-page  page  Fallback Page  [available]  latest=-  Plain description",
            ]
        );

        let empty = json!({ "listings": [] });
        assert_eq!(
            format_plugin_ops_human(empty.as_object().unwrap()).unwrap(),
            vec!["(no market listings)"]
        );
    }

    #[test]
    fn plugin_search_query_and_fetch_get_a_180_second_socket_timeout() {
        let base = 120;
        let query = PluginCommand::Search {
            command: PluginSearchCommand::Query {
                queries: vec!["rust".to_string()],
                mode: None,
                channels: Vec::new(),
                limit: None,
                no_cache: false,
            },
        };
        let fetch = PluginCommand::Search {
            command: PluginSearchCommand::Fetch {
                urls: vec!["https://a.test".to_string()],
                channels: Vec::new(),
            },
        };
        assert_eq!(plugin_command_timeout(&query, base), 180);
        assert_eq!(plugin_command_timeout(&fetch, base), 180);
        assert_eq!(plugin_command_timeout(&query, 300), 300);
        assert_eq!(
            plugin_command_timeout(
                &PluginCommand::Search {
                    command: PluginSearchCommand::List,
                },
                base,
            ),
            base
        );
    }

    #[test]
    fn plugin_search_human_output_formats_listing_config_and_sources() {
        let listing = json!({
            "sources": [
                {
                    "sourceKey": "builtin:search-x:firecrawl",
                    "pluginId": "builtin:search-x",
                    "pluginName": "SearchX",
                    "searchId": "firecrawl",
                    "name": "Firecrawl",
                    "description": "Web search",
                    "reads": true,
                    "searches": true,
                    "readPriority": true,
                    "keyOptional": false,
                    "needUrl": false,
                    "keysUrl": "https://firecrawl.dev",
                    "providerId": "firecrawl",
                    "enabled": true,
                    "fallbackOnly": false,
                    "order": 1,
                    "timeoutSecs": 30,
                    "modes": ["fast", "balanced", "full"]
                },
                {
                    "sourceKey": "builtin:search-x:github",
                    "pluginId": "builtin:search-x",
                    "pluginName": "SearchX",
                    "searchId": "github",
                    "name": "GitHub",
                    "description": "",
                    "reads": true,
                    "searches": false,
                    "readPriority": false,
                    "keyOptional": true,
                    "needUrl": true,
                    "keysUrl": "",
                    "providerId": "",
                    "enabled": false,
                    "fallbackOnly": true,
                    "order": 2,
                    "timeoutSecs": 20,
                    "modes": []
                }
            ],
            "cacheEntries": 7,
            "endpointUrl": "http://127.0.0.1:37123/mcp/plugins",
            "gatewayRunning": true,
            "mcpServerId": "mcp-1",
            "mcpSynced": true
        });
        let lines = format_plugin_ops_human(listing.as_object().unwrap()).unwrap();
        assert_eq!(
            lines,
            vec![
                "endpoint:       http://127.0.0.1:37123/mcp/plugins",
                "gateway:        yes",
                "mcp server:     mcp-1",
                "mcp synced:     yes",
                "cache entries:  7",
                "sources:        2",
                "  builtin:search-x:firecrawl  Firecrawl  plugin=SearchX  [enabled]  [read-priority]  modes=fast,balanced,full  order=1  timeout=30s  reads=yes searches=yes",
                "  builtin:search-x:github  GitHub  plugin=SearchX  [disabled]  [fallback-only]  modes=-  order=2  timeout=20s  reads=yes searches=no",
            ]
        );

        let empty_listing = json!({
            "sources": [],
            "cacheEntries": 0,
            "endpointUrl": "http://127.0.0.1:37123/mcp/plugins",
            "gatewayRunning": false,
            "mcpServerId": null,
            "mcpSynced": false,
        });
        let lines = format_plugin_ops_human(empty_listing.as_object().unwrap()).unwrap();
        assert_eq!(lines[5], "(no search sources)");

        let config = json!({
            "defaultMode": "balanced",
            "defaultLimit": 20,
            "fastLimit": 10,
            "fastTimeoutSecs": 5,
            "cacheEnabled": true,
            "cacheTtlSecs": 300,
            "cacheMaxEntries": 500,
            "mcpMaxResponseChars": 50000,
            "mcpMaxContentChars": 1500,
            "mcpMaxFetchContentChars": 10000,
            "mcpMaxQueries": 3,
            "mcpDefaultLimit": 8,
            "fetchOrder": ["builtin:search-x:firecrawl", "builtin:search-x:tavily"],
            "sources": [{
                "sourceKey": "builtin:search-x:firecrawl",
                "enabled": true,
                "fallbackOnly": false,
                "order": 0,
                "timeoutSecs": 30,
                "modes": ["fast"]
            }]
        });
        let lines = format_plugin_ops_human(config.as_object().unwrap()).unwrap();
        assert_eq!(lines[0], "mode:           balanced");
        assert_eq!(lines[1], "default limit:  20");
        assert_eq!(lines[2], "fast limit:     10");
        assert_eq!(lines[3], "fast timeout:   5s");
        assert_eq!(lines[4], "cache:          yes (ttl=300s, max=500)");
        assert_eq!(lines[5], "mcp response:   50000 chars");
        assert_eq!(lines[6], "mcp content:    1500 chars");
        assert_eq!(lines[7], "mcp fetch:      10000 chars");
        assert_eq!(lines[8], "mcp queries:    max=3 default-limit=8");
        assert_eq!(
            lines[9],
            "fetch order:    builtin:search-x:firecrawl, builtin:search-x:tavily"
        );
        assert_eq!(lines[10], "sources:        1");
        assert_eq!(
            lines[11],
            "  builtin:search-x:firecrawl  [enabled]  modes=fast  order=0  timeout=30s"
        );

        let auto_fetch = json!({
            "defaultMode": "balanced",
            "defaultLimit": 20,
            "fastLimit": 10,
            "fastTimeoutSecs": 5,
            "cacheEnabled": false,
            "cacheTtlSecs": 0,
            "cacheMaxEntries": 1,
            "mcpMaxResponseChars": 1000,
            "mcpMaxContentChars": 100,
            "mcpMaxFetchContentChars": 100,
            "mcpMaxQueries": 1,
            "mcpDefaultLimit": 1,
            "fetchOrder": [],
            "sources": []
        });
        let lines = format_plugin_ops_human(auto_fetch.as_object().unwrap()).unwrap();
        assert_eq!(lines[9], "fetch order:    (auto)");

        let source = json!({
            "sourceKey": "builtin:search-x:firecrawl",
            "enabled": false,
            "fallbackOnly": true,
            "order": 2,
            "timeoutSecs": 30,
            "modes": ["fast"]
        });
        assert_eq!(
            format_plugin_ops_human(source.as_object().unwrap()).unwrap(),
            vec![
                "builtin:search-x:firecrawl  [disabled]  [fallback-only]  modes=fast  order=2  timeout=30s"
            ]
        );

        assert_eq!(
            format_plugin_ops_human(json!({ "cleared": 4 }).as_object().unwrap()).unwrap(),
            vec!["cleared:        4 cache entries"]
        );
    }

    #[test]
    fn plugin_search_human_output_formats_query_and_fetch_results() {
        let query = json!({
            "mode": "balanced",
            "queries": [{
                "query": "rust",
                "results": [{
                    "title": "Rust",
                    "url": "https://rust.test",
                    "content": "Rust   is\na systems language",
                    "publishedAt": "2026-01-01",
                    "sources": ["firecrawl", "tavily"],
                    "score": 0.9
                }],
                "channels": ["firecrawl", "tavily"],
                "channelElapsedMs": { "tavily": 80, "firecrawl": 70 },
                "cached": false,
                "elapsedMs": 90,
                "errors": [{ "channel": "searxng", "error": "boom" }],
                "truncated": true,
                "omittedResults": 2
            }],
            "elapsedMs": 120
        });
        let lines = format_plugin_ops_human(query.as_object().unwrap()).unwrap();
        assert_eq!(
            lines,
            vec![
                "mode:           balanced",
                "elapsed:        120ms",
                "query:          rust",
                "  results=1  cached=no  elapsed=90ms  channels=firecrawl=70ms, tavily=80ms  [truncated]  omitted=2",
                "  #1 Rust",
                "     https://rust.test",
                "     score=0.9  sources=firecrawl, tavily  published=2026-01-01",
                "     Rust is a systems language",
                "  error: searxng: boom",
            ]
        );

        let empty_query = json!({
            "mode": "fast",
            "queries": [{
                "query": "nothing",
                "results": [],
                "channels": ["firecrawl"],
                "channelElapsedMs": {},
                "cached": true,
                "elapsedMs": 1,
                "errors": [],
                "truncated": false,
                "omittedResults": 0
            }],
            "elapsedMs": 2
        });
        let lines = format_plugin_ops_human(empty_query.as_object().unwrap()).unwrap();
        assert_eq!(
            lines[3],
            "  results=0  cached=yes  elapsed=1ms  channels=firecrawl"
        );
        assert_eq!(lines[4], "  (no results)");

        let fetch = json!({
            "pages": [
                {
                    "url": "https://a.test",
                    "title": "Page A",
                    "content": "Hello\n world",
                    "channel": "firecrawl",
                    "elapsedMs": 40,
                    "truncated": true,
                    "error": null
                },
                {
                    "url": "https://b.test",
                    "title": "",
                    "content": "ignored",
                    "channel": "tavily",
                    "elapsedMs": 10,
                    "truncated": false,
                    "error": "timeout"
                }
            ],
            "elapsedMs": 60,
            "truncated": true,
            "omittedPages": 1
        });
        let lines = format_plugin_ops_human(fetch.as_object().unwrap()).unwrap();
        assert_eq!(
            lines,
            vec![
                "elapsed:        60ms",
                "truncated:      yes",
                "omitted pages:  1",
                "https://a.test  channel=firecrawl  elapsed=40ms  Page A  [truncated]",
                "  Hello world",
                "https://b.test  channel=tavily  elapsed=10ms  error=timeout",
            ]
        );

        let empty_fetch = json!({
            "pages": [],
            "elapsedMs": 0,
            "truncated": false,
            "omittedPages": 0
        });
        let lines = format_plugin_ops_human(empty_fetch.as_object().unwrap()).unwrap();
        assert_eq!(lines[3], "(no pages)");
    }

    #[test]
    fn plugin_ops_human_output_formats_provider_account_and_sort_results() {
        assert_eq!(
            format_plugin_ops_human(
                json!({ "provider": "demo", "strategy": "sticky" })
                    .as_object()
                    .unwrap()
            )
            .unwrap(),
            vec!["provider:       demo", "strategy:       sticky"]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({ "provider": "demo", "proxy": { "mode": "profile", "proxyId": "corp" } })
                    .as_object()
                    .unwrap()
            )
            .unwrap(),
            vec![
                "provider:       demo",
                "proxy:          profile  proxyId=corp",
            ]
        );
        assert_eq!(
            format_plugin_ops_human(json!({ "provider": "demo", "proxy": null }).as_object().unwrap())
                .unwrap(),
            vec!["provider:       demo", "proxy:          none"]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({
                    "provider": "demo",
                    "headerOverrides": [
                        {"op": "set", "name": "Authorization", "value": "***"},
                        {"op": "rename", "from": "x-a", "to": "x-b"}
                    ],
                    "bodyOverrides": [
                        {"op": "set", "path": "metadata.tier", "value": "gold"},
                        {"op": "delete", "path": "old.field"}
                    ]
                })
                .as_object()
                .unwrap()
            )
            .unwrap(),
            vec![
                "provider:       demo",
                "header overrides: 2",
                "  [1] set Authorization = ***",
                "  [2] rename x-a -> x-b",
                "body overrides: 2",
                "  [1] set metadata.tier = \"gold\"",
                "  [2] delete old.field",
            ]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({
                    "provider": "demo",
                    "transformOptions": {
                        "forceArrayInstructions": false,
                        "forceArrayInputs": true,
                        "forceArrayStop": true,
                        "replaceDeveloperRoleWithSystem": false,
                        "reasoningEffortMapping": [
                            {"from": "high", "to": "medium"}
                        ]
                    }
                })
                .as_object()
                .unwrap()
            )
            .unwrap(),
            vec![
                "provider:       demo",
                "transform options: forceArrayInputs, forceArrayStop",
                "reasoning mapping: high -> medium",
            ]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({
                    "provider": "demo",
                    "transformOptions": {
                        "forceArrayInstructions": false,
                        "forceArrayInputs": false,
                        "forceArrayStop": false,
                        "replaceDeveloperRoleWithSystem": false,
                        "reasoningEffortMapping": []
                    }
                })
                .as_object()
                .unwrap()
            )
            .unwrap(),
            vec![
                "provider:       demo",
                "transform options: (none)",
                "reasoning mapping: (none)",
            ]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({
                    "provider": "demo",
                    "account": "alice",
                    "proxy": { "mode": "direct" }
                })
                .as_object()
                .unwrap()
            )
            .unwrap(),
            vec![
                "provider:       demo",
                "account:        alice",
                "proxy:          direct",
            ]
        );

        let meta = json!({
            "id": "acct-1",
            "pluginId": "demo",
            "providerId": "demo-provider",
            "displayName": "Alice",
            "enabled": true,
            "sortIndex": 2
        });
        assert_eq!(
            format_plugin_ops_human(meta.as_object().unwrap()).unwrap(),
            vec![
                "account:        acct-1  Alice",
                "plugin:         demo",
                "provider:       demo-provider",
                "enabled:        yes",
            ]
        );
        let meta_no_provider = json!({
            "id": "acct-1",
            "pluginId": "demo",
            "providerId": "",
            "displayName": "acct-1",
            "enabled": false,
            "sortIndex": 0
        });
        assert_eq!(
            format_plugin_ops_human(meta_no_provider.as_object().unwrap()).unwrap(),
            vec![
                "account:        acct-1",
                "plugin:         demo",
                "enabled:        no",
            ]
        );

        assert_eq!(
            format_plugin_ops_human(
                json!({ "sortMode": "custom", "order": ["b", "a"] })
                    .as_object()
                    .unwrap()
            )
            .unwrap(),
            vec!["sort mode:      custom", "order:          b, a"]
        );
        assert_eq!(
            format_plugin_ops_human(
                json!({ "sortMode": "default", "order": [] })
                    .as_object()
                    .unwrap()
            )
            .unwrap(),
            vec!["sort mode:      default", "order:          (none)"]
        );

        let summary = json!({
            "account": "alice",
            "provider": "demo",
            "authType": "oauth",
            "displayName": "Alice A",
            "enabled": false,
            "sortIndex": 3
        });
        assert_eq!(
            summarize_item(&summary),
            "alice  Alice A  provider=demo  auth=oauth  [disabled]  sort=3"
        );
    }

    fn task_temp_file(label: &str, content: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "aitoolbox-task-{label}-{}-{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn task_value_and_secret_specs_parse_json_types_and_environment() {
        assert_eq!(
            parse_task_value_spec("count=3").unwrap(),
            ("count".to_string(), json!(3))
        );
        assert_eq!(
            parse_task_value_spec("ratio=1.5").unwrap(),
            ("ratio".to_string(), json!(1.5))
        );
        assert_eq!(
            parse_task_value_spec("enabled=true").unwrap(),
            ("enabled".to_string(), json!(true))
        );
        assert_eq!(
            parse_task_value_spec("tags=[\"a\",\"b\"]").unwrap(),
            ("tags".to_string(), json!(["a", "b"]))
        );
        assert_eq!(
            parse_task_value_spec("config={\"a\":1}").unwrap(),
            ("config".to_string(), json!({ "a": 1 }))
        );
        assert_eq!(
            parse_task_value_spec("empty=null").unwrap(),
            ("empty".to_string(), Value::Null)
        );
        assert_eq!(
            parse_task_value_spec("name=hello world").unwrap(),
            ("name".to_string(), json!("hello world"))
        );
        assert_eq!(
            parse_task_value_spec("blank=").unwrap(),
            ("blank".to_string(), json!(""))
        );
        assert_eq!(
            parse_task_value_spec("key=a=b").unwrap(),
            ("key".to_string(), json!("a=b"))
        );
        for bad in ["noequals", "=value", "  =value"] {
            let error = parse_task_value_spec(bad).unwrap_err();
            assert!(matches!(error, Failure::Usage(_)), "{bad}");
            assert_eq!(error.exit_code(), 2);
        }

        let env_name = "AITOOLBOX_TEST_TASK_SECRET_ENV";
        std::env::set_var(env_name, "s3cr3t");
        assert_eq!(
            parse_task_secret_env_spec(&format!("TOKEN={env_name}")).unwrap(),
            ("TOKEN".to_string(), "s3cr3t".to_string())
        );
        std::env::remove_var(env_name);

        for bad in [
            "TOKEN".to_string(),
            "=AITOOLBOX_TEST_TASK_SECRET_ENV".to_string(),
            "TOKEN=".to_string(),
            "TOKEN=AITOOLBOX_MISSING_TASK_SECRET_ENV_XYZ".to_string(),
        ] {
            let error = parse_task_secret_env_spec(&bad).unwrap_err();
            assert!(matches!(error, Failure::Usage(_)), "{bad}");
            assert_eq!(error.exit_code(), 2);
        }

        let empty_env = "AITOOLBOX_TEST_TASK_SECRET_EMPTY";
        std::env::set_var(empty_env, "   ");
        let error = parse_task_secret_env_spec(&format!("TOKEN={empty_env}")).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        std::env::remove_var(empty_env);

        assert_eq!(normalize_secret_stdin("secret\r\n"), "secret");
        assert_eq!(normalize_secret_stdin("secret\n"), "secret");
        assert_eq!(normalize_secret_stdin("secret"), "secret");
    }

    #[test]
    fn task_proxy_selection_flags_validate_and_build_bodies() {
        assert_eq!(task_proxy_selection(None, None).unwrap(), None);
        assert_eq!(
            task_proxy_selection(Some(" Profile "), Some(" office ")).unwrap(),
            Some(json!({ "mode": "profile", "proxyId": "office" }))
        );
        for mode in ["inherit", "SYSTEM", "direct"] {
            assert_eq!(
                task_proxy_selection(Some(mode), None).unwrap(),
                Some(json!({ "mode": mode.to_ascii_lowercase() }))
            );
        }
        for (mode, id) in [
            (None, Some("office")),
            (Some("direct"), Some("office")),
            (Some("profile"), None),
            (Some("profile"), Some("  ")),
            (Some("   "), None),
            (Some("bogus"), None),
            (Some("system"), Some("office")),
        ] {
            let error = task_proxy_selection(mode, id).unwrap_err();
            assert!(
                matches!(error, Failure::Usage(_)),
                "{mode:?}/{id:?}: {error:?}"
            );
            assert_eq!(error.exit_code(), 2, "{mode:?}/{id:?}");
        }

        // The task command validators surface the same usage errors.
        let error = validate_plugin_tasks_command(&PluginTasksCommand::Create {
            fields: TaskCreateFields {
                script_id: Some("demo".to_string()),
                name: Some("Demo".to_string()),
                proxy_mode: Some("profile".to_string()),
                ..TaskCreateFields::default()
            },
        })
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error = validate_plugin_tasks_command(&PluginTasksCommand::Set {
            id: "task-1".to_string(),
            fields: TaskUpdateFields {
                proxy_id: Some("office".to_string()),
                ..TaskUpdateFields::default()
            },
        })
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
        validate_plugin_tasks_command(&PluginTasksCommand::Set {
            id: "task-1".to_string(),
            fields: TaskUpdateFields {
                proxy_mode: Some("profile".to_string()),
                proxy_id: Some("office".to_string()),
                ..TaskUpdateFields::default()
            },
        })
        .unwrap();

        // PATCH body can clear a stored override with --proxy-mode inherit.
        let body = task_update_body(&TaskUpdateFields {
            proxy_mode: Some("inherit".to_string()),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(body, json!({ "proxySelection": { "mode": "inherit" } }));
    }

    #[test]
    fn task_create_body_builds_and_merges_flags() {
        let env_name = "AITOOLBOX_TEST_TASK_CREATE_SECRET";
        std::env::set_var(env_name, "create-secret");
        let fields = TaskCreateFields {
            script_id: Some("demo-script".to_string()),
            name: Some("Demo task".to_string()),
            description: Some("Runs the demo".to_string()),
            cron: Some("*/5 * * * *".to_string()),
            timezone: Some("Asia/Shanghai".to_string()),
            interval: None,
            timeout_secs: Some(45),
            disabled: true,
            notify_allowed: Some(false),
            notify_on_failure: Some(true),
            max_retries: Some(3),
            retry_delay_minutes: Some(15),
            jitter_minutes: Some(10),
            proxy_mode: Some("profile".to_string()),
            proxy_id: Some("office".to_string()),
            domains: vec!["example.com".to_string(), "api.example.com".to_string()],
            values: vec![
                "count=3".to_string(),
                "enabled=true".to_string(),
                "name=hello".to_string(),
                "tags=[\"a\"]".to_string(),
                "empty=null".to_string(),
                "config={\"k\":1}".to_string(),
            ],
            secret_envs: vec![format!("TOKEN={env_name}")],
            secret_stdin: None,
            json_body: None,
        };
        let body = task_create_body(&fields).unwrap();
        assert_eq!(
            body,
            json!({
                "scriptId": "demo-script",
                "name": "Demo task",
                "description": "Runs the demo",
                "schedule": { "kind": "cron", "expr": "*/5 * * * *", "timezone": "Asia/Shanghai" },
                "timeoutSecs": 45,
                "enabled": false,
                "notifyAllowed": false,
                "notifyOnFailure": true,
                "maxRetries": 3,
                "retryDelayMinutes": 15,
                "jitterMinutes": 10,
                "proxySelection": { "mode": "profile", "proxyId": "office" },
                "domains": ["example.com", "api.example.com"],
                "values": {
                    "count": 3,
                    "enabled": true,
                    "name": "hello",
                    "tags": ["a"],
                    "empty": null,
                    "config": { "k": 1 }
                },
                "secrets": { "TOKEN": "create-secret" }
            })
        );

        let interval_body = task_create_body(&TaskCreateFields {
            script_id: Some("demo".to_string()),
            name: Some("Demo".to_string()),
            interval: Some(15),
            ..TaskCreateFields::default()
        })
        .unwrap();
        assert_eq!(
            interval_body,
            json!({
                "scriptId": "demo",
                "name": "Demo",
                "schedule": { "kind": "interval", "minutes": 15 }
            })
        );

        let json_path = task_temp_file(
            "create-merge",
            &json!({
                "scriptId": "old-script",
                "name": "Old name",
                "description": "Keep me",
                "schedule": { "kind": "interval", "minutes": 1 },
                "timeoutSecs": 10,
                "enabled": true,
                "notifyAllowed": true,
                "notifyOnFailure": true,
                "maxRetries": 1,
                "retryDelayMinutes": 5,
                "domains": ["old.example.com"],
                "values": { "keep": 1, "count": 0 },
                "secrets": { "OLD": "keep-secret" }
            })
            .to_string(),
        );
        let merged = task_create_body(&TaskCreateFields {
            script_id: Some("new-script".to_string()),
            name: Some("New name".to_string()),
            cron: Some("0 9 * * *".to_string()),
            timezone: Some("UTC".to_string()),
            timeout_secs: Some(60),
            disabled: true,
            notify_allowed: Some(false),
            notify_on_failure: Some(false),
            max_retries: Some(4),
            retry_delay_minutes: Some(45),
            jitter_minutes: Some(25),
            domains: vec!["new.example.com".to_string()],
            values: vec!["count=7".to_string(), "remove=null".to_string()],
            secret_envs: vec![format!("NEW={env_name}")],
            json_body: Some(json_path.to_string_lossy().to_string()),
            ..TaskCreateFields::default()
        })
        .unwrap();
        assert_eq!(merged["scriptId"], "new-script");
        assert_eq!(merged["name"], "New name");
        assert_eq!(merged["description"], "Keep me");
        assert_eq!(
            merged["schedule"],
            json!({ "kind": "cron", "expr": "0 9 * * *", "timezone": "UTC" })
        );
        assert_eq!(merged["timeoutSecs"], 60);
        assert_eq!(merged["enabled"], false);
        assert_eq!(merged["notifyAllowed"], false);
        assert_eq!(merged["notifyOnFailure"], false);
        assert_eq!(merged["maxRetries"], 4);
        assert_eq!(merged["retryDelayMinutes"], 45);
        assert_eq!(merged["jitterMinutes"], 25);
        assert_eq!(merged["domains"], json!(["new.example.com"]));
        assert_eq!(
            merged["values"],
            json!({ "keep": 1, "count": 7, "remove": null })
        );
        assert_eq!(
            merged["secrets"],
            json!({ "OLD": "keep-secret", "NEW": "create-secret" })
        );
        std::fs::remove_file(&json_path).ok();
        std::env::remove_var(env_name);

        // JSON body alone can supply scriptId/name.
        let json_only_path = task_temp_file(
            "create-json-only",
            r#"{"scriptId":"from-json","name":"From JSON"}"#,
        );
        let json_only = task_create_body(&TaskCreateFields {
            json_body: Some(json_only_path.to_string_lossy().to_string()),
            ..TaskCreateFields::default()
        })
        .unwrap();
        assert_eq!(
            json_only,
            json!({ "scriptId": "from-json", "name": "From JSON" })
        );
        std::fs::remove_file(&json_only_path).ok();
    }

    #[test]
    fn task_update_body_builds_partial_patch_and_clear_flags() {
        let env_name = "AITOOLBOX_TEST_TASK_UPDATE_SECRET";
        std::env::set_var(env_name, "update-secret");
        let fields = TaskUpdateFields {
            enable: true,
            disable: false,
            cron: Some("0 9 * * *".to_string()),
            timezone: Some("Asia/Shanghai".to_string()),
            interval: None,
            timeout_secs: Some(45),
            notify_allowed: Some(true),
            notify_on_failure: Some(false),
            max_retries: Some(2),
            retry_delay_minutes: Some(20),
            jitter_minutes: Some(10),
            proxy_mode: Some("direct".to_string()),
            proxy_id: None,
            name: Some("Renamed".to_string()),
            description: Some("Updated".to_string()),
            domains: vec!["a.example.com".to_string()],
            clear_domains: false,
            values: vec![
                "count=5".to_string(),
                "remove=null".to_string(),
                "flag=false".to_string(),
            ],
            secret_envs: vec![format!("TOKEN={env_name}")],
            secret_stdin: None,
            clear_secrets: vec!["OLD_TOKEN".to_string()],
            json_body: None,
        };
        let body = task_update_body(&fields).unwrap();
        assert_eq!(
            body,
            json!({
                "enabled": true,
                "schedule": { "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" },
                "timeoutSecs": 45,
                "notifyAllowed": true,
                "notifyOnFailure": false,
                "maxRetries": 2,
                "retryDelayMinutes": 20,
                "jitterMinutes": 10,
                "proxySelection": { "mode": "direct" },
                "name": "Renamed",
                "description": "Updated",
                "domains": ["a.example.com"],
                "values": { "count": 5, "remove": null, "flag": false },
                "secrets": { "TOKEN": "update-secret" },
                "clearSecrets": ["OLD_TOKEN"]
            })
        );

        let cron_without_timezone = task_update_body(&TaskUpdateFields {
            cron: Some("*/10 * * * *".to_string()),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(
            cron_without_timezone,
            json!({ "schedule": { "kind": "cron", "expr": "*/10 * * * *" } })
        );

        let interval = task_update_body(&TaskUpdateFields {
            interval: Some(10),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(
            interval,
            json!({ "schedule": { "kind": "interval", "minutes": 10 } })
        );

        let clear_domains = task_update_body(&TaskUpdateFields {
            clear_domains: true,
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(clear_domains, json!({ "domains": [] }));

        // Each failure-alert/retry flag counts as a change on its own.
        let notify_on_failure_only = task_update_body(&TaskUpdateFields {
            notify_on_failure: Some(false),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(
            notify_on_failure_only,
            json!({ "notifyOnFailure": false })
        );
        let max_retries_only = task_update_body(&TaskUpdateFields {
            max_retries: Some(0),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(max_retries_only, json!({ "maxRetries": 0 }));
        let retry_delay_only = task_update_body(&TaskUpdateFields {
            retry_delay_minutes: Some(1),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(retry_delay_only, json!({ "retryDelayMinutes": 1 }));

        // `jitterMinutes` alone counts as a change, including an explicit 0.
        assert!(!task_update_has_changes(&TaskUpdateFields::default()));
        let jitter_fields = TaskUpdateFields {
            jitter_minutes: Some(0),
            ..TaskUpdateFields::default()
        };
        assert!(task_update_has_changes(&jitter_fields));
        let jitter_only = task_update_body(&jitter_fields).unwrap();
        assert_eq!(jitter_only, json!({ "jitterMinutes": 0 }));

        let json_path = task_temp_file(
            "update-merge",
            &json!({
                "name": "Base name",
                "schedule": { "kind": "interval", "minutes": 10 },
                "notifyOnFailure": true,
                "maxRetries": 1,
                "retryDelayMinutes": 5,
                "domains": ["old.example.com"],
                "values": { "keep": "yes" },
                "secrets": { "KEEP": "keep-secret" },
                "clearSecrets": ["BASE"]
            })
            .to_string(),
        );
        let merged = task_update_body(&TaskUpdateFields {
            disable: true,
            clear_domains: true,
            notify_on_failure: Some(false),
            max_retries: Some(5),
            retry_delay_minutes: Some(60),
            jitter_minutes: Some(30),
            values: vec!["remove=null".to_string()],
            clear_secrets: vec!["NEW".to_string()],
            json_body: Some(json_path.to_string_lossy().to_string()),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(merged["enabled"], false);
        assert_eq!(merged["name"], "Base name");
        assert_eq!(merged["notifyOnFailure"], false);
        assert_eq!(merged["maxRetries"], 5);
        assert_eq!(merged["retryDelayMinutes"], 60);
        assert_eq!(merged["jitterMinutes"], 30);
        assert_eq!(merged["domains"], json!([]));
        assert_eq!(merged["values"], json!({ "keep": "yes", "remove": null }));
        assert_eq!(merged["secrets"], json!({ "KEEP": "keep-secret" }));
        assert_eq!(merged["clearSecrets"], json!(["NEW"]));
        std::fs::remove_file(&json_path).ok();
        std::env::remove_var(env_name);

        let json_only_path = task_temp_file("update-json-only", r#"{"enabled":false}"#);
        let json_only = task_update_body(&TaskUpdateFields {
            json_body: Some(json_only_path.to_string_lossy().to_string()),
            ..TaskUpdateFields::default()
        })
        .unwrap();
        assert_eq!(json_only, json!({ "enabled": false }));
        std::fs::remove_file(&json_only_path).ok();
    }

    #[test]
    fn task_action_cron_preview_script_and_notify_bodies() {
        assert_eq!(
            task_action_body("refresh", None).unwrap(),
            json!({ "actionId": "refresh" })
        );
        let draft_path = task_temp_file("action-draft", r#"{"account":"alice"}"#);
        assert_eq!(
            task_action_body("refresh", Some(draft_path.to_str().unwrap())).unwrap(),
            json!({ "actionId": "refresh", "draftValues": { "account": "alice" } })
        );
        std::fs::remove_file(&draft_path).ok();
        assert_eq!(task_action_body("  ", None).unwrap_err().exit_code(), 2);
        let bad_json_path = task_temp_file("action-bad", "[]");
        assert_eq!(
            task_action_body("refresh", Some(bad_json_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&bad_json_path).ok();

        assert_eq!(
            task_cron_preview_body("*/5 * * * *", 5, None).unwrap(),
            json!({ "expr": "*/5 * * * *", "count": 5 })
        );
        assert_eq!(
            task_cron_preview_body("  ", 5, None).unwrap_err().exit_code(),
            2
        );
        assert_eq!(
            task_cron_preview_body("*/5 * * * *", 5, Some(" Asia/Shanghai ")).unwrap(),
            json!({ "expr": "*/5 * * * *", "count": 5, "timezone": "Asia/Shanghai" })
        );
        assert_eq!(
            task_cron_preview_body("*/5 * * * *", 5, Some("  "))
                .unwrap_err()
                .exit_code(),
            2
        );

        let script_path = task_temp_file("script-import", "/* @ai-toolbox-task-plugin */\nrun();\n");
        assert_eq!(
            task_script_source_body(script_path.to_str().unwrap()).unwrap(),
            json!({ "rawScript": "/* @ai-toolbox-task-plugin */\nrun();\n" })
        );
        assert_eq!(task_script_source_body("  ").unwrap_err().exit_code(), 2);
        let empty_script_path = task_temp_file("script-empty", "  \n");
        assert_eq!(
            task_script_source_body(empty_script_path.to_str().unwrap())
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&script_path).ok();
        std::fs::remove_file(&empty_script_path).ok();

        assert_eq!(
            task_script_patch_body(true, false, Some(false)).unwrap(),
            json!({ "enabled": true, "notifyAllowed": false })
        );
        assert_eq!(
            task_script_patch_body(false, true, None).unwrap(),
            json!({ "enabled": false })
        );
        assert_eq!(
            task_script_patch_body(true, true, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_script_patch_body(false, false, None)
                .unwrap_err()
                .exit_code(),
            2
        );

        assert_eq!(
            task_script_preview_body(Some("demo"), None, None, None, None, None).unwrap(),
            json!({ "scriptId": "demo" })
        );
        assert_eq!(
            task_script_preview_body(
                Some("demo"),
                None,
                None,
                None,
                None,
                Some(" task-1 "),
            )
            .unwrap(),
            json!({ "scriptId": "demo", "sourceTaskId": "task-1" })
        );
        assert_eq!(
            task_script_preview_body(Some("demo"), None, None, None, None, Some("  "))
                .unwrap_err()
                .exit_code(),
            2
        );
        let preview_script_path = task_temp_file("script-preview", "/* header */\nrun();\n");
        let values_path = task_temp_file("script-preview-values", r#"{"count":2}"#);
        assert_eq!(
            task_script_preview_body(
                None,
                Some(preview_script_path.to_str().unwrap()),
                None,
                Some("refresh"),
                Some(values_path.to_str().unwrap()),
                None,
            )
            .unwrap(),
            json!({
                "rawScript": "/* header */\nrun();\n",
                "actionId": "refresh",
                "values": { "count": 2 }
            })
        );
        let preview_body_path = task_temp_file(
            "script-preview-body",
            r#"{"scriptId":"from-json","values":{"a":1}}"#,
        );
        assert_eq!(
            task_script_preview_body(
                None,
                None,
                Some(preview_body_path.to_str().unwrap()),
                Some("go"),
                None,
                Some("task-2"),
            )
            .unwrap(),
            json!({
                "scriptId": "from-json",
                "values": { "a": 1 },
                "actionId": "go",
                "sourceTaskId": "task-2"
            })
        );
        std::fs::remove_file(&preview_script_path).ok();
        std::fs::remove_file(&values_path).ok();
        std::fs::remove_file(&preview_body_path).ok();

        assert_eq!(
            task_script_preview_body(None, None, None, None, None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_script_preview_body(Some("demo"), Some("file.js"), None, None, None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_script_preview_body(None, Some("-"), None, None, Some("-"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_script_preview_body(None, None, Some("-"), None, Some("-"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        let empty_preview_path = task_temp_file("script-preview-empty", " ");
        assert_eq!(
            task_script_preview_body(
                None,
                Some(empty_preview_path.to_str().unwrap()),
                None,
                None,
                None,
                None,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        std::fs::remove_file(&empty_preview_path).ok();
        let bad_values_path = task_temp_file("script-preview-bad-values", "[]");
        assert_eq!(
            task_script_preview_body(
                Some("demo"),
                None,
                None,
                None,
                Some(bad_values_path.to_str().unwrap()),
                None,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        std::fs::remove_file(&bad_values_path).ok();

        assert_eq!(
            task_notify_set_body(Some(true), None).unwrap(),
            json!({ "desktop": { "enabled": true } })
        );
        let notify_path = task_temp_file(
            "notify-set",
            r#"{"desktop":{"enabled":false,"extra":1},"channels":[{"id":"ch-1"}]}"#,
        );
        assert_eq!(
            task_notify_set_body(None, Some(notify_path.to_str().unwrap())).unwrap(),
            json!({
                "desktop": { "enabled": false, "extra": 1 },
                "channels": [{ "id": "ch-1" }]
            })
        );
        assert_eq!(
            task_notify_set_body(Some(true), Some(notify_path.to_str().unwrap())).unwrap(),
            json!({
                "desktop": { "enabled": true, "extra": 1 },
                "channels": [{ "id": "ch-1" }]
            })
        );
        std::fs::remove_file(&notify_path).ok();
        assert_eq!(task_notify_set_body(None, None).unwrap_err().exit_code(), 2);

        assert_eq!(
            task_notify_test_body("telegram", None, None).unwrap(),
            json!({ "channel": "telegram" })
        );
        let notify_draft_path =
            task_temp_file("notify-test-draft", r#"{"desktop":{"enabled":false}}"#);
        assert_eq!(
            task_notify_test_body(
                "telegram",
                Some("ch-1"),
                Some(notify_draft_path.to_str().unwrap()),
            )
            .unwrap(),
            json!({
                "channel": "telegram",
                "channelId": "ch-1",
                "draftPatch": { "desktop": { "enabled": false } }
            })
        );
        std::fs::remove_file(&notify_draft_path).ok();
        assert_eq!(
            task_notify_test_body("  ", None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_notify_test_body("telegram", Some("  "), None)
                .unwrap_err()
                .exit_code(),
            2
        );
    }

    #[test]
    fn task_captcha_bodies_merge_flags_json_and_env_keys() {
        // captcha set: global switches + proxySelection.
        assert_eq!(
            task_captcha_set_body(
                Some(true),
                Some(TaskCaptchaProxyMode::Profile),
                Some("corp"),
                None,
            )
            .unwrap(),
            json!({
                "enabled": true,
                "proxySelection": { "mode": "profile", "proxyId": "corp" }
            })
        );
        assert_eq!(
            task_captcha_set_body(None, None, Some("home"), None).unwrap(),
            json!({ "proxySelection": { "mode": "profile", "proxyId": "home" } })
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::Inherit), None, None).unwrap(),
            json!({ "proxySelection": { "mode": "inherit" } })
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::System), None, None).unwrap(),
            json!({ "proxySelection": { "mode": "system" } })
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::Direct), None, None).unwrap(),
            json!({ "proxySelection": { "mode": "direct" } })
        );
        let set_path = task_temp_file(
            "captcha-set",
            r#"{"enabled":false,"proxySelection":{"mode":"direct"}}"#,
        );
        let set_payload = set_path.to_str().unwrap();
        assert_eq!(
            task_captcha_set_body(None, None, None, Some(set_payload)).unwrap(),
            json!({ "enabled": false, "proxySelection": { "mode": "direct" } })
        );
        assert_eq!(
            task_captcha_set_body(
                Some(true),
                Some(TaskCaptchaProxyMode::Profile),
                Some("corp"),
                Some(set_payload),
            )
            .unwrap(),
            json!({
                "enabled": true,
                "proxySelection": { "mode": "profile", "proxyId": "corp" }
            })
        );
        std::fs::remove_file(&set_path).ok();
        assert_eq!(
            task_captcha_set_body(None, None, None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::Profile), None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::Inherit), Some("corp"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::Direct), Some("corp"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_set_body(None, Some(TaskCaptchaProxyMode::System), Some("corp"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_set_body(None, None, Some("   "), None)
                .unwrap_err()
                .exit_code(),
            2
        );

        // captcha test: optional serviceId + optional draftPatch.
        assert_eq!(task_captcha_test_body(None, None).unwrap(), json!({}));
        assert_eq!(
            task_captcha_test_body(Some(" svc-1 "), None).unwrap(),
            json!({ "serviceId": "svc-1" })
        );
        assert_eq!(
            task_captcha_test_body(Some("  "), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        let draft_path = task_temp_file(
            "captcha-test-draft",
            r#"{"services":[{"preset":"custom","apiKey":"test-key"}]}"#,
        );
        assert_eq!(
            task_captcha_test_body(None, Some(draft_path.to_str().unwrap())).unwrap(),
            json!({
                "draftPatch": { "services": [{ "preset": "custom", "apiKey": "test-key" }] }
            })
        );
        assert_eq!(
            task_captcha_test_body(Some("svc-1"), Some(draft_path.to_str().unwrap())).unwrap(),
            json!({
                "serviceId": "svc-1",
                "draftPatch": { "services": [{ "preset": "custom", "apiKey": "test-key" }] }
            })
        );
        std::fs::remove_file(&draft_path).ok();
        let array_path = task_temp_file("captcha-test-array", "[]");
        assert_eq!(
            task_captcha_test_body(None, Some(array_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&array_path).ok();

        // captcha service add: empty body or preset; explicit flags override JSON.
        assert_eq!(TaskCaptchaPreset::Custom.as_api_str(), "custom");
        assert_eq!(
            task_captcha_service_body(
                Some(TaskCaptchaPreset::Custom),
                None,
                None,
                None,
                None,
                false,
                None,
                None,
                false,
            )
            .unwrap(),
            json!({ "preset": "custom" })
        );
        assert_eq!(
            task_captcha_service_body(
                Some(TaskCaptchaPreset::FlareSolverr),
                Some(" Local "),
                Some(" http://127.0.0.1:8191 "),
                Some(30),
                Some(true),
                false,
                Some("  test-key\r\n"),
                None,
                false,
            )
            .unwrap(),
            json!({
                "preset": "flaresolverr",
                "name": "Local",
                "baseUrl": "http://127.0.0.1:8191",
                "timeoutSecs": 30,
                "enabled": true,
                "apiKey": "test-key"
            })
        );
        assert_eq!(
            task_captcha_service_body(
                None, None, None, None, None, false, None, None, false
            )
            .unwrap(),
            json!({})
        );
        let service_json = task_temp_file(
            "captcha-service-add",
            r#"{"preset":"custom","baseUrl":"https://base.example","apiKey":"base-key","timeoutSecs":30}"#,
        );
        let service_payload = service_json.to_str().unwrap();
        assert_eq!(
            task_captcha_service_body(
                None,
                Some("Override"),
                Some("https://override.example"),
                Some(120),
                Some(false),
                false,
                Some("fresh-key"),
                Some(service_payload),
                false,
            )
            .unwrap(),
            json!({
                "preset": "custom",
                "name": "Override",
                "baseUrl": "https://override.example",
                "timeoutSecs": 120,
                "enabled": false,
                "apiKey": "fresh-key"
            })
        );
        // service update: an explicit key conflicts with --clear-api-key / JSON clearApiKey.
        assert_eq!(
            task_captcha_service_body(
                None, None, None, None, None, true, None, None, true,
            )
            .unwrap(),
            json!({ "clearApiKey": true })
        );
        assert_eq!(
            task_captcha_service_body(
                None,
                None,
                None,
                None,
                None,
                true,
                Some("test-key"),
                None,
                true,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        let clear_path = task_temp_file("captcha-service-clear", r#"{"clearApiKey":true}"#);
        assert_eq!(
            task_captcha_service_body(
                None,
                None,
                None,
                None,
                None,
                false,
                Some("test-key"),
                Some(clear_path.to_str().unwrap()),
                true,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        std::fs::remove_file(&clear_path).ok();
        let empty_json = task_temp_file("captcha-service-empty", "{}");
        assert_eq!(
            task_captcha_service_body(
                None,
                None,
                None,
                None,
                None,
                false,
                None,
                Some(empty_json.to_str().unwrap()),
                true,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        std::fs::remove_file(&empty_json).ok();
        std::fs::remove_file(&service_json).ok();
        assert_eq!(
            task_captcha_service_body(
                None,
                Some("  "),
                None,
                None,
                None,
                false,
                None,
                None,
                false,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_service_body(
                None,
                None,
                Some("  "),
                None,
                None,
                false,
                None,
                None,
                false,
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_service_body(
                None, None, None, Some(9), None, false, None, None, false
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_service_body(
                None, None, None, Some(181), None, false, None, None, false
            )
            .unwrap_err()
            .exit_code(),
            2
        );
        assert_eq!(
            task_captcha_service_body(
                None,
                None,
                None,
                None,
                None,
                false,
                Some("  "),
                None,
                false,
            )
            .unwrap_err()
            .exit_code(),
            2
        );

        // Reorder ids are trimmed, non-empty and unique.
        assert_eq!(
            normalize_captcha_service_ids(&[" b ".to_string(), "a".to_string()]).unwrap(),
            vec!["b".to_string(), "a".to_string()]
        );
        assert_eq!(
            normalize_captcha_service_ids(&[]).unwrap_err().exit_code(),
            2
        );
        assert_eq!(
            normalize_captcha_service_ids(&["a".to_string(), " ".to_string()])
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            normalize_captcha_service_ids(&["a".to_string(), " a ".to_string()])
                .unwrap_err()
                .exit_code(),
            2
        );

        // Env key resolution trims values and reports missing/empty variables.
        let env_name = "AITOOLBOX_TEST_CAPTCHA_KEY";
        std::env::set_var(env_name, "  test-env-key\n");
        assert_eq!(read_captcha_env_key(env_name).unwrap(), "test-env-key");
        std::env::remove_var(env_name);
        assert_eq!(read_captcha_env_key(env_name).unwrap_err().exit_code(), 2);
        let empty_env_name = "AITOOLBOX_TEST_CAPTCHA_EMPTY_KEY";
        std::env::set_var(empty_env_name, "   ");
        assert_eq!(
            read_captcha_env_key(empty_env_name)
                .unwrap_err()
                .exit_code(),
            2
        );
        std::env::remove_var(empty_env_name);
    }

    #[test]
    fn task_captcha_service_update_rejects_clear_api_key_with_json_api_key() {
        let update_command = |source: &str| PluginTasksCommand::Captcha {
            command: PluginTaskCaptchaCommand::Service {
                command: PluginTaskCaptchaServiceCommand::Update {
                    service_id: "svc-1".to_string(),
                    name: None,
                    preset: None,
                    base_url: None,
                    timeout_secs: None,
                    enabled: None,
                    clear_api_key: true,
                    api_key_env: None,
                    api_key_stdin: false,
                    json_body: Some(source.to_string()),
                },
            },
        };

        let conflicting_path = task_temp_file(
            "captcha-service-clear-json-key",
            r#"{"apiKey":"json-new-key"}"#,
        );
        let source = conflicting_path.to_str().unwrap();
        let error = task_captcha_service_update_body(
            None,
            None,
            None,
            None,
            None,
            true,
            None,
            Some(source),
        )
        .unwrap_err();
        assert!(matches!(error, Failure::Usage(_)), "{error:?}");
        assert_eq!(error.exit_code(), 2);
        let error = validate_plugin_tasks_command(&update_command(source)).unwrap_err();
        assert!(matches!(error, Failure::Usage(_)), "{error:?}");
        assert_eq!(error.exit_code(), 2);
        std::fs::remove_file(&conflicting_path).ok();

        // A blank JSON apiKey is not a new key and remains allowed with --clear-api-key.
        let blank_path = task_temp_file(
            "captcha-service-clear-json-blank-key",
            r#"{"apiKey":"   "}"#,
        );
        let source = blank_path.to_str().unwrap();
        validate_plugin_tasks_command(&update_command(source)).unwrap();
        assert_eq!(
            task_captcha_service_update_body(
                None,
                None,
                None,
                None,
                None,
                true,
                None,
                Some(source),
            )
            .unwrap(),
            json!({ "apiKey": "   ", "clearApiKey": true })
        );
        std::fs::remove_file(&blank_path).ok();
    }

    #[test]
    fn task_notify_send_body_merges_json_and_explicit_fields() {
        assert_eq!(
            task_notify_send_body(Some("Deploy"), Some("All jobs passed"), None, None).unwrap(),
            json!({ "title": "Deploy", "body": "All jobs passed" })
        );
        assert_eq!(
            task_notify_send_body(Some("Deploy"), None, None, None).unwrap(),
            json!({ "title": "Deploy" })
        );
        assert_eq!(
            task_notify_send_body(None, None, Some("line one\nline two"), None).unwrap(),
            json!({ "body": "line one\nline two" })
        );

        let payload_path = task_temp_file(
            "notify-send",
            r#"{"title":"Base title","body":"Base body","data":{"env":"staging","source":"example.com"}}"#,
        );
        let payload = payload_path.to_str().unwrap();
        assert_eq!(
            task_notify_send_body(None, None, None, Some(payload)).unwrap(),
            json!({
                "title": "Base title",
                "body": "Base body",
                "data": { "env": "staging", "source": "example.com" }
            })
        );
        assert_eq!(
            task_notify_send_body(Some("Override title"), None, None, Some(payload)).unwrap(),
            json!({
                "title": "Override title",
                "body": "Base body",
                "data": { "env": "staging", "source": "example.com" }
            })
        );
        assert_eq!(
            task_notify_send_body(None, None, Some("Stdin body"), Some(payload)).unwrap(),
            json!({
                "title": "Base title",
                "body": "Stdin body",
                "data": { "env": "staging", "source": "example.com" }
            })
        );
        std::fs::remove_file(&payload_path).ok();

        // Trailing CR/LF is stripped; internal line breaks stay intact.
        assert_eq!(
            normalize_notify_stdin_body("first line\r\nsecond line\r\n\r\n"),
            "first line\r\nsecond line"
        );
        assert_eq!(normalize_notify_stdin_body("single line\n"), "single line");
        assert_eq!(
            normalize_notify_stdin_body("no trailing newline"),
            "no trailing newline"
        );

        // Local validation: missing arguments, blank title+body, conflicting stdin.
        assert_eq!(
            task_notify_send_body(None, None, None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_notify_send_body(Some("   "), Some(" \n\t"), None, None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_notify_send_body(None, Some("body"), Some("stdin"), None)
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            task_notify_send_body(None, None, Some("stdin"), Some("-"))
                .unwrap_err()
                .exit_code(),
            2
        );
        let empty_object_path = task_temp_file("notify-send-empty", "{}");
        assert_eq!(
            task_notify_send_body(None, None, None, Some(empty_object_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&empty_object_path).ok();
        let blank_fields_path =
            task_temp_file("notify-send-blank", r#"{"title":"  ","body":"\n"}"#);
        assert_eq!(
            task_notify_send_body(None, None, None, Some(blank_fields_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&blank_fields_path).ok();
        let array_path = task_temp_file("notify-send-array", r#"["not","an","object"]"#);
        assert_eq!(
            task_notify_send_body(None, None, None, Some(array_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&array_path).ok();
        // An explicit blank --title overrides the JSON title, leaving nothing to send.
        let titled_path = task_temp_file("notify-send-titled", r#"{"title":"Base title"}"#);
        assert_eq!(
            task_notify_send_body(Some("  "), None, None, Some(titled_path.to_str().unwrap()))
                .unwrap_err()
                .exit_code(),
            2
        );
        std::fs::remove_file(&titled_path).ok();
    }

    #[test]
    fn plugin_page_policy_body_and_path_cover_explicit_switches_and_encoding() {
        assert_eq!(
            plugin_page_policy_body(Some(true), None).unwrap(),
            json!({ "allowExternalCsp": true })
        );
        assert_eq!(
            plugin_page_policy_body(None, Some(false)).unwrap(),
            json!({ "allowSameOrigin": false })
        );
        assert_eq!(
            plugin_page_policy_body(Some(true), Some(false)).unwrap(),
            json!({ "allowExternalCsp": true, "allowSameOrigin": false })
        );
        assert_eq!(
            plugin_page_policy_body(None, None).unwrap_err().exit_code(),
            2
        );

        assert_eq!(
            plugin_page_policy_path("demo-plugin"),
            "/v1/plugins/demo-plugin/page-policy"
        );
        assert_eq!(
            plugin_page_policy_path("demo plugin/demo"),
            "/v1/plugins/demo%20plugin%2Fdemo/page-policy"
        );
    }

    #[test]
    fn plugin_tasks_reject_invalid_arguments_before_connecting() {
        for args in [
            vec!["tasks", "get", "  "],
            vec!["tasks", "delete", " "],
            vec!["tasks", "duplicate", " "],
            vec!["tasks", "run", " "],
            vec!["tasks", "stop", " "],
            vec!["tasks", "runs", " "],
            vec!["tasks", "runs-clear", " "],
            vec!["tasks", "action", "demo", " "],
            vec!["tasks", "action", " ", "refresh"],
            vec!["tasks", "cron-preview", "  "],
            vec!["tasks", "cron-preview", "*/5 * * * *", "--timezone", "  "],
            vec!["tasks", "create"],
            vec!["tasks", "create", "--script-id", "demo"],
            vec!["tasks", "create", "--script-id", " ", "--name", "Demo"],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--timezone",
                "UTC",
            ],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--value",
                "=1",
            ],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--value",
                "bad",
            ],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--secret-env",
                "TOKEN",
            ],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--secret-env",
                "TOKEN=AITOOLBOX_MISSING_TASK_ENV_XYZ",
            ],
            vec![
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo",
                "--secret-stdin",
                "TOKEN",
                "--json-body",
                "-",
            ],
            vec!["tasks", "set", "demo"],
            vec!["tasks", "set", " ", "--enable"],
            vec!["tasks", "set", "demo", "--timezone", "UTC"],
            vec!["tasks", "set", "demo", "--value", "bad"],
            vec![
                "tasks",
                "set",
                "demo",
                "--secret-stdin",
                "TOKEN",
                "--json-body",
                "-",
            ],
            vec!["tasks", "scripts", "get", " "],
            vec!["tasks", "scripts", "import", " "],
            vec!["tasks", "scripts", "parse", " "],
            vec!["tasks", "scripts", "export", " "],
            vec!["tasks", "scripts", "delete", " "],
            vec!["tasks", "scripts", "patch", "demo"],
            vec!["tasks", "scripts", "patch", " ", "--enable"],
            vec!["tasks", "scripts", "preview", "--script-id", " "],
            vec![
                "tasks",
                "scripts",
                "preview",
                "--script-id",
                "demo",
                "--source-task-id",
                " ",
            ],
            vec![
                "tasks",
                "scripts",
                "preview",
                "--file",
                "-",
                "--values-json",
                "-",
            ],
            vec![
                "tasks",
                "scripts",
                "preview",
                "--json-body",
                "-",
                "--values-json",
                "-",
            ],
            vec![
                "tasks",
                "scripts",
                "preview",
                "--script-id",
                "demo",
                "--action",
                " ",
            ],
            vec!["tasks", "notify", "set"],
            vec!["tasks", "notify", "test", "--channel", " "],
            vec!["tasks", "captcha", "set"],
            vec!["tasks", "captcha", "set", "--proxy-mode", "profile"],
            vec![
                "tasks",
                "captcha",
                "set",
                "--proxy-mode",
                "inherit",
                "--proxy-profile-id",
                "corp",
            ],
            vec!["tasks", "captcha", "set", "--json-body", " "],
            vec!["tasks", "captcha", "test", "--service-id", " "],
            vec!["tasks", "captcha", "test", "--json-body", " "],
            vec!["tasks", "captcha", "service", "add", "--timeout-secs", "9"],
            vec!["tasks", "captcha", "service", "add", "--timeout-secs", "181"],
            vec!["tasks", "captcha", "service", "add", "--base-url", " "],
            vec!["tasks", "captcha", "service", "add", "--name", " "],
            vec!["tasks", "captcha", "service", "add", "--api-key-env", " "],
            vec![
                "tasks",
                "captcha",
                "service",
                "add",
                "--api-key-env",
                "AITOOLBOX_TEST_MISSING_CAPTCHA_ENV",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "add",
                "--api-key-stdin",
                "--json-body",
                "-",
            ],
            vec!["tasks", "captcha", "service", "add", "--json-body", " "],
            vec!["tasks", "captcha", "service", "update", " "],
            vec!["tasks", "captcha", "service", "update", "svc-1"],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                " ",
                "--enabled",
                "true",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--clear-api-key",
                "--api-key-env",
                "AITOOLBOX_TEST_CAPTCHA_KEY",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--clear-api-key",
                "--api-key-stdin",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--name",
                " ",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--timeout-secs",
                "9",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--api-key-env",
                " ",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--api-key-env",
                "AITOOLBOX_TEST_MISSING_CAPTCHA_ENV",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--api-key-stdin",
                "--json-body",
                "-",
            ],
            vec![
                "tasks",
                "captcha",
                "service",
                "update",
                "svc-1",
                "--json-body",
                " ",
            ],
            vec!["tasks", "captcha", "service", "delete", " "],
            vec!["tasks", "captcha", "service", "reorder", "a", " "],
            vec!["tasks", "captcha", "service", "reorder", "a", "a"],
            vec![
                "tasks",
                "notify",
                "test",
                "--channel",
                "telegram",
                "--channel-id",
                " ",
            ],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file =
                Some(std::path::PathBuf::from("/nonexistent/aitoolbox-control.json"));
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error = run_plugin(&cli, command)
                .expect_err("invalid task arguments must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }
    }

    #[test]
    fn plugin_notify_send_and_page_policy_reject_invalid_arguments_before_connecting() {
        let missing_control_file = std::env::temp_dir().join(format!(
            "aitoolbox-cli-missing-control-{}.json",
            std::process::id()
        ));
        for args in [
            vec!["tasks", "notify", "send"],
            vec!["tasks", "notify", "send", "--title", "   "],
            vec!["tasks", "notify", "send", "--json-body", "  "],
            vec![
                "tasks",
                "notify",
                "send",
                "--body-stdin",
                "--json-body",
                "-",
            ],
            vec!["page-policy", "get", "  "],
            vec!["page-policy", "set", "  ", "--allow-external-csp", "true"],
            vec!["page-policy", "set", "demo-plugin"],
        ] {
            let mut cli = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin"].iter().copied())
                    .chain(args.iter().copied()),
            )
            .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
            cli.control_file = Some(missing_control_file.clone());
            let Command::Plugin { command } = &cli.command else {
                panic!("expected plugin command");
            };
            let error =
                run_plugin(&cli, command).expect_err("invalid arguments must fail locally");
            assert_eq!(error.exit_code(), 2, "{args:?}: {error:?}");
            assert!(matches!(error, Failure::Usage(_)), "{args:?}");
        }
    }

    #[test]
    fn plugin_tasks_http_requests_use_expected_methods_paths_and_bodies() {
        let env_name = "AITOOLBOX_TEST_TASK_HTTP_SECRET";
        std::env::set_var(env_name, "http-secret");
        let secret_env_spec = format!("TOKEN={env_name}");
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "create",
                "--script-id",
                "demo",
                "--name",
                "Demo task",
                "--description",
                "Desc",
                "--cron",
                "*/5 * * * *",
                "--timezone",
                "Asia/Shanghai",
                "--timeout-secs",
                "30",
                "--disabled",
                "--notify-allowed",
                "false",
                "--notify-on-failure",
                "false",
                "--max-retries",
                "3",
                "--retry-delay-minutes",
                "15",
                "--domain",
                "example.com",
                "--value",
                "count=3",
                "--value",
                "flag=true",
                "--secret-env",
                &secret_env_spec,
            ],
            json!({ "id": "task-1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks");
        assert_eq!(
            body,
            json!({
                "scriptId": "demo",
                "name": "Demo task",
                "description": "Desc",
                "schedule": { "kind": "cron", "expr": "*/5 * * * *", "timezone": "Asia/Shanghai" },
                "timeoutSecs": 30,
                "enabled": false,
                "notifyAllowed": false,
                "notifyOnFailure": false,
                "maxRetries": 3,
                "retryDelayMinutes": 15,
                "domains": ["example.com"],
                "values": { "count": 3, "flag": true },
                "secrets": { "TOKEN": "http-secret" }
            })
        );
        std::env::remove_var(env_name);

        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "set",
                "demo",
                "--disable",
                "--cron",
                "0 9 * * *",
                "--timezone",
                "UTC",
                "--notify-allowed",
                "true",
                "--notify-on-failure",
                "true",
                "--max-retries",
                "2",
                "--retry-delay-minutes",
                "30",
                "--name",
                "Renamed",
                "--description",
                "Updated",
                "--domain",
                "a.example.com",
                "--value",
                "count=5",
                "--value",
                "remove=null",
                "--clear-secret",
                "OLD",
            ],
            json!({ "id": "demo" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PATCH");
        assert_eq!(path, "/v1/plugins/tasks/demo");
        assert_eq!(
            body,
            json!({
                "enabled": false,
                "schedule": { "kind": "cron", "expr": "0 9 * * *", "timezone": "UTC" },
                "notifyAllowed": true,
                "notifyOnFailure": true,
                "maxRetries": 2,
                "retryDelayMinutes": 30,
                "name": "Renamed",
                "description": "Updated",
                "domains": ["a.example.com"],
                "values": { "count": 5, "remove": null },
                "clearSecrets": ["OLD"]
            })
        );

        let (_, request) = run_plugin_mock(
            &["tasks", "set", "demo", "--clear-domains"],
            json!({ "id": "demo" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PATCH");
        assert_eq!(path, "/v1/plugins/tasks/demo");
        assert_eq!(body, json!({ "domains": [] }));

        let (_, request) = run_plugin_mock(
            &["tasks", "delete", "demo"],
            json!({ "deleted": true, "id": "demo" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/tasks/demo");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["tasks", "duplicate", "demo"],
            json!({ "id": "copy" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/demo/duplicate");
        assert_eq!(body, json!({}));

        let (_, request) = run_plugin_mock(
            &["tasks", "action", "demo", "refresh"],
            json!({ "outcome": { "success": true, "status": "success" } }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/demo/action");
        assert_eq!(body, json!({ "actionId": "refresh" }));

        let draft_path = task_temp_file("http-action-draft", r#"{"account":"alice"}"#);
        let draft_str = draft_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &["tasks", "action", "demo", "refresh", "--json-body", &draft_str],
            json!({ "outcome": { "success": true, "status": "success" } }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/demo/action");
        assert_eq!(
            body,
            json!({ "actionId": "refresh", "draftValues": { "account": "alice" } })
        );
        std::fs::remove_file(&draft_path).ok();

        let (_, request) = run_plugin_mock(
            &["tasks", "runs-clear", "demo"],
            json!({ "ok": true }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/tasks/demo/runs");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["tasks", "cron-preview", "*/5 * * * *"],
            json!({ "valid": true, "nextRuns": [], "error": null }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/cron-preview");
        assert_eq!(body, json!({ "expr": "*/5 * * * *", "count": 5 }));

        let (_, request) = run_plugin_mock(
            &["tasks", "cron-preview", "*/5 * * * *", "--count", "3"],
            json!({ "valid": true, "nextRuns": [], "error": null }),
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, json!({ "expr": "*/5 * * * *", "count": 3 }));

        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "cron-preview",
                "*/5 * * * *",
                "--timezone",
                " Asia/Shanghai ",
            ],
            json!({ "valid": true, "nextRuns": [], "error": null }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/cron-preview");
        assert_eq!(
            body,
            json!({ "expr": "*/5 * * * *", "count": 5, "timezone": "Asia/Shanghai" })
        );

        let (_, request) = run_plugin_mock(&["tasks", "scripts", "list"], json!([]));
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/tasks/scripts");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "get", "s1"],
            json!({ "id": "s1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/tasks/scripts/s1");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "delete", "s1"],
            json!({ "deleted": true, "id": "s1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/tasks/scripts/s1");
        assert_eq!(body, Value::Null);

        let script_path = task_temp_file("http-script", "/* @ai-toolbox-task-plugin */\nrun();\n");
        let script_str = script_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "import", &script_str],
            json!({ "id": "s1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts/import");
        assert_eq!(
            body,
            json!({ "rawScript": "/* @ai-toolbox-task-plugin */\nrun();\n" })
        );

        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "parse", &script_str],
            json!({ "script": {}, "rawScript": "..." }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts/parse");
        assert_eq!(
            body,
            json!({ "rawScript": "/* @ai-toolbox-task-plugin */\nrun();\n" })
        );

        let save_path = task_temp_file("http-script-save", r#"{"id":"s1","name":"Demo"}"#);
        let save_str = save_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "save", "--json-body", &save_str],
            json!({ "id": "s1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts");
        assert_eq!(body, json!({ "id": "s1", "name": "Demo" }));

        let export_response = json!({
            "filename": "demo.task.js",
            "content": "/* @ai-toolbox-task-plugin */\nrun();\n"
        });
        let (value, request) = run_plugin_mock(
            &["tasks", "scripts", "export", "s1"],
            export_response.clone(),
        );
        assert_eq!(value, export_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/tasks/scripts/s1/export");
        assert_eq!(body, Value::Null);

        let output_path = std::env::temp_dir().join(format!(
            "aitoolbox-task-export-{}.task.js",
            std::process::id()
        ));
        let output_str = output_path.to_string_lossy().to_string();
        let (value, request) = run_plugin_mock(
            &["tasks", "scripts", "export", "s1", "--output", &output_str],
            export_response.clone(),
        );
        assert_eq!(
            value,
            json!({
                "exportedPath": output_str,
                "bytes": export_response["content"].as_str().unwrap().len()
            })
        );
        assert_eq!(
            std::fs::read_to_string(&output_path).unwrap(),
            export_response["content"].as_str().unwrap()
        );
        let (_, _, body) = parse_mock_request(&request);
        assert_eq!(body, Value::Null);

        let (value, _) = run_plugin_mock(
            &[
                "tasks",
                "scripts",
                "export",
                "s1",
                "--output",
                &output_str,
                "--json",
            ],
            export_response.clone(),
        );
        assert_eq!(value, export_response);
        std::fs::remove_file(&output_path).ok();

        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "scripts",
                "patch",
                "s1",
                "--enable",
                "--notify-allowed",
                "false",
            ],
            json!({ "id": "s1" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PATCH");
        assert_eq!(path, "/v1/plugins/tasks/scripts/s1");
        assert_eq!(body, json!({ "enabled": true, "notifyAllowed": false }));

        let (_, request) = run_plugin_mock(
            &["tasks", "scripts", "preview", "--script-id", "demo"],
            json!({ "outcome": {}, "storage": {} }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts/preview");
        assert_eq!(body, json!({ "scriptId": "demo" }));

        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "scripts",
                "preview",
                "--script-id",
                "demo",
                "--source-task-id",
                " task-1 ",
            ],
            json!({ "outcome": {}, "storage": {} }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts/preview");
        assert_eq!(body, json!({ "scriptId": "demo", "sourceTaskId": "task-1" }));

        let values_path = task_temp_file("http-preview-values", r#"{"count":2}"#);
        let values_str = values_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "scripts",
                "preview",
                "--file",
                &script_str,
                "--action",
                "refresh",
                "--values-json",
                &values_str,
            ],
            json!({ "outcome": {}, "storage": {} }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/scripts/preview");
        assert_eq!(
            body,
            json!({
                "rawScript": "/* @ai-toolbox-task-plugin */\nrun();\n",
                "actionId": "refresh",
                "values": { "count": 2 }
            })
        );
        std::fs::remove_file(&script_path).ok();
        std::fs::remove_file(&save_path).ok();
        std::fs::remove_file(&values_path).ok();

        let (_, request) = run_plugin_mock(
            &["tasks", "notify", "get"],
            json!({ "desktop": { "enabled": true }, "channels": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/tasks/notify");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &["tasks", "notify", "set", "--desktop-enabled", "false"],
            json!({ "desktop": { "enabled": false }, "channels": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/tasks/notify");
        assert_eq!(body, json!({ "desktop": { "enabled": false } }));

        let notify_body_path = task_temp_file(
            "http-notify-set",
            r#"{"desktop":{"enabled":false},"channels":[{"id":"ch-1"}]}"#,
        );
        let notify_body_str = notify_body_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "notify",
                "set",
                "--json-body",
                &notify_body_str,
                "--desktop-enabled",
                "true",
            ],
            json!({ "desktop": { "enabled": true }, "channels": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/tasks/notify");
        assert_eq!(
            body,
            json!({
                "desktop": { "enabled": true },
                "channels": [{ "id": "ch-1" }]
            })
        );

        let notify_draft_path =
            task_temp_file("http-notify-test-draft", r#"{"desktop":{"enabled":false}}"#);
        let notify_draft_str = notify_draft_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "notify",
                "test",
                "--channel",
                "telegram",
                "--channel-id",
                "ch-1",
                "--json-body",
                &notify_draft_str,
            ],
            json!({ "channel": "telegram", "ok": true, "message": "Test notification sent" }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/notify/test");
        assert_eq!(
            body,
            json!({
                "channel": "telegram",
                "channelId": "ch-1",
                "draftPatch": { "desktop": { "enabled": false } }
            })
        );
        std::fs::remove_file(&notify_body_path).ok();
        std::fs::remove_file(&notify_draft_path).ok();
    }

    #[test]
    fn plugin_notify_send_and_page_policy_http_requests_use_expected_routes() {
        let send_response = json!({
            "sent": true,
            "channels": ["webhook", "telegram"],
            "errors": []
        });
        let (value, request) = run_plugin_mock(
            &[
                "tasks",
                "notify",
                "send",
                "--title",
                "Deploy finished",
                "--body",
                "All jobs passed",
            ],
            send_response.clone(),
        );
        assert_eq!(value, send_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/notify/send");
        assert_eq!(
            body,
            json!({ "title": "Deploy finished", "body": "All jobs passed" })
        );

        let send_payload_path = task_temp_file(
            "http-notify-send",
            r#"{"title":"Base title","body":"Base body","data":{"env":"staging"}}"#,
        );
        let send_payload_str = send_payload_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "notify",
                "send",
                "--json-body",
                &send_payload_str,
                "--title",
                "Override title",
            ],
            json!({ "sent": true, "channels": ["webhook"], "errors": [] }),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/notify/send");
        assert_eq!(
            body,
            json!({
                "title": "Override title",
                "body": "Base body",
                "data": { "env": "staging" }
            })
        );
        std::fs::remove_file(&send_payload_path).ok();

        let page_policy_response = json!({
            "pluginId": "demo-plugin",
            "pageCsp": {
                "scriptSrc": ["'self'", "https://cdn.example.com"],
                "connectSrc": ["https://api.example.com"],
                "imgSrc": [],
                "frameSrc": []
            },
            "hasDeclaredPageCsp": true,
            "allowExternalCsp": true,
            "allowSameOrigin": false,
            "effectiveAllowSameOrigin": false,
            "isolatedOrigin": false,
            "isolatedOriginReason": ""
        });
        let (value, request) = run_plugin_mock(
            &["page-policy", "get", "demo-plugin"],
            page_policy_response.clone(),
        );
        assert_eq!(value, page_policy_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/demo-plugin/page-policy");
        assert_eq!(body, Value::Null);

        let (_, request) = run_plugin_mock(
            &[
                "page-policy",
                "set",
                "demo-plugin",
                "--allow-external-csp",
                "true",
            ],
            page_policy_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/demo-plugin/page-policy");
        assert_eq!(body, json!({ "allowExternalCsp": true }));

        let (_, request) = run_plugin_mock(
            &[
                "page-policy",
                "set",
                "demo-plugin",
                "--allow-external-csp",
                "false",
                "--allow-same-origin",
                "true",
            ],
            page_policy_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/demo-plugin/page-policy");
        assert_eq!(
            body,
            json!({ "allowExternalCsp": false, "allowSameOrigin": true })
        );

        let (_, request) = run_plugin_mock(
            &["page-policy", "get", "demo plugin/demo"],
            page_policy_response,
        );
        let (method, path, _) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/demo%20plugin%2Fdemo/page-policy");
    }

    #[test]
    fn plugin_tasks_run_action_and_script_preview_get_longer_socket_timeouts() {
        let base = 120;
        let run = PluginCommand::Tasks {
            command: PluginTasksCommand::Run {
                id: "demo".to_string(),
            },
        };
        let action = PluginCommand::Tasks {
            command: PluginTasksCommand::Action {
                id: "demo".to_string(),
                action_id: "refresh".to_string(),
                json_body: None,
            },
        };
        let preview = PluginCommand::Tasks {
            command: PluginTasksCommand::Scripts {
                command: PluginTaskScriptsCommand::Preview {
                    script_id: Some("demo".to_string()),
                    file: None,
                    json_body: None,
                    action: None,
                    values_json: None,
                    source_task_id: None,
                },
            },
        };
        let list = PluginCommand::Tasks {
            command: PluginTasksCommand::List,
        };
        let scripts_list = PluginCommand::Tasks {
            command: PluginTasksCommand::Scripts {
                command: PluginTaskScriptsCommand::List,
            },
        };
        assert_eq!(plugin_command_timeout(&run, base), 330);
        assert_eq!(plugin_command_timeout(&action, base), 330);
        assert_eq!(plugin_command_timeout(&preview, base), 330);
        assert_eq!(plugin_command_timeout(&list, base), base);
        assert_eq!(plugin_command_timeout(&scripts_list, base), base);
        assert_eq!(plugin_command_timeout(&run, 400), 400);
        assert_eq!(plugin_command_timeout(&action, 400), 400);
        assert_eq!(plugin_command_timeout(&preview, 400), 400);
    }

    #[test]
    fn plugin_task_captcha_requests_use_expected_routes() {
        let settings_response = json!({
            "enabled": true,
            "proxySelection": { "mode": "inherit" },
            "services": [{
                "id": "svc-1",
                "name": "Primary",
                "preset": "custom",
                "enabled": true,
                "baseUrl": "https://solver.example.com",
                "hasApiKey": true,
                "timeoutSecs": 60,
                "turnstile": { "enabled": true },
                "cfClearance": { "enabled": false },
                "probe": { "enabled": false }
            }]
        });
        let (value, request) =
            run_plugin_mock(&["tasks", "captcha", "get"], settings_response.clone());
        assert_eq!(value, settings_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/tasks/captcha");
        assert_eq!(body, Value::Null);

        // captcha set updates global switches + proxy selection only.
        let set_body_path = task_temp_file(
            "http-captcha-set",
            r#"{"enabled":false,"proxySelection":{"mode":"direct"}}"#,
        );
        let set_body_str = set_body_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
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
                &set_body_str,
            ],
            settings_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/tasks/captcha");
        assert_eq!(
            body,
            json!({
                "enabled": true,
                "proxySelection": { "mode": "profile", "proxyId": "corp" }
            })
        );
        std::fs::remove_file(&set_body_path).ok();

        // captcha service add with an env key.
        let env_name = "AITOOLBOX_TEST_CAPTCHA_HTTP_KEY";
        std::env::set_var(env_name, "test-env-key");
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "captcha",
                "service",
                "add",
                "--preset",
                "custom",
                "--name",
                "Primary",
                "--base-url",
                "https://solver.example.com/",
                "--timeout-secs",
                "90",
                "--enabled",
                "true",
                "--api-key-env",
                env_name,
            ],
            settings_response.clone(),
        );
        std::env::remove_var(env_name);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/captcha/services");
        assert_eq!(
            body,
            json!({
                "preset": "custom",
                "name": "Primary",
                "baseUrl": "https://solver.example.com/",
                "timeoutSecs": 90,
                "enabled": true,
                "apiKey": "test-env-key"
            })
        );

        // captcha service add from JSON only (flaresolverr preset).
        let add_path = task_temp_file("http-captcha-service-add", r#"{"preset":"flaresolverr"}"#);
        let add_str = add_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &["tasks", "captcha", "service", "add", "--json-body", &add_str],
            settings_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/captcha/services");
        assert_eq!(body, json!({ "preset": "flaresolverr" }));
        std::fs::remove_file(&add_path).ok();

        // captcha service update targets /services/:id (encoded) with clearApiKey.
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "captcha",
                "service",
                "update",
                "svc 1/主",
                "--name",
                "Renamed",
                "--clear-api-key",
            ],
            settings_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PATCH");
        assert_eq!(
            path,
            "/v1/plugins/tasks/captcha/services/svc%201%2F%E4%B8%BB"
        );
        assert_eq!(body, json!({ "name": "Renamed", "clearApiKey": true }));

        // captcha service delete sends no body.
        let (_, request) = run_plugin_mock(
            &["tasks", "captcha", "service", "delete", "svc 1"],
            settings_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/v1/plugins/tasks/captcha/services/svc%201");
        assert_eq!(body, Value::Null);

        // captcha service reorder uses PUT /services/reorder with serviceIds.
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "captcha",
                "service",
                "reorder",
                "svc-2",
                "svc-1",
            ],
            settings_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/tasks/captcha/services/reorder");
        assert_eq!(body, json!({ "serviceIds": ["svc-2", "svc-1"] }));

        let test_response = json!({
            "ok": true,
            "probeSkipped": false,
            "serviceId": "svc-1",
            "errorCode": null,
            "message": null,
            "balance": {
                "balance": 10.0,
                "quotaTotal": 100.5,
                "quotaUsed": 90.0,
                "dailyLimit": 50.0,
                "dailyUsed": 3.0
            }
        });
        let (value, request) =
            run_plugin_mock(&["tasks", "captcha", "test"], test_response.clone());
        assert_eq!(value, test_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/captcha/test");
        assert_eq!(body, json!({}));

        let (_, request) = run_plugin_mock(
            &["tasks", "captcha", "test", "--service-id", "svc-1"],
            test_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/captcha/test");
        assert_eq!(body, json!({ "serviceId": "svc-1" }));

        let draft_path = task_temp_file(
            "http-captcha-test-draft",
            r#"{"baseUrl":"https://draft.example","apiKey":"test-key"}"#,
        );
        let draft_str = draft_path.to_string_lossy().to_string();
        let (_, request) = run_plugin_mock(
            &[
                "tasks",
                "captcha",
                "test",
                "--service-id",
                "svc-1",
                "--json-body",
                &draft_str,
            ],
            test_response.clone(),
        );
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/tasks/captcha/test");
        assert_eq!(
            body,
            json!({
                "serviceId": "svc-1",
                "draftPatch": {
                    "baseUrl": "https://draft.example",
                    "apiKey": "test-key"
                }
            })
        );
        std::fs::remove_file(&draft_path).ok();
    }

    #[test]
    fn captcha_settings_and_test_human_output_is_readable() {
        let settings = json!({
            "enabled": true,
            "proxySelection": { "mode": "inherit" },
            "services": [{
                "id": "svc-1",
                "name": "Custom Solver",
                "preset": "custom",
                "enabled": true,
                "baseUrl": "https://solver.example.com",
                "hasApiKey": true,
                "timeoutSecs": 60,
                "turnstile": { "enabled": true },
                "cfClearance": { "enabled": true },
                "probe": { "enabled": true }
            }, {
                "id": "svc-2",
                "name": "Local Flare",
                "preset": "flaresolverr",
                "enabled": false,
                "baseUrl": "http://127.0.0.1:8191",
                "hasApiKey": false,
                "timeoutSecs": 45,
                "turnstile": { "enabled": false },
                "cfClearance": { "enabled": true },
                "probe": { "enabled": false }
            }]
        });
        assert_eq!(
            format_task_captcha_settings(settings.as_object().unwrap()),
            vec![
                "enabled:        enabled",
                "proxy mode:     inherit",
                "proxy profile:  -",
                "services:       2",
                "  #1 svc-1 Custom Solver [custom] enabled=true capabilities=turnstile,cf_clearance probe=true hasApiKey=true timeout=60s baseUrl=https://solver.example.com",
                "  #2 svc-2 Local Flare [flaresolverr] enabled=false capabilities=cf_clearance probe=false hasApiKey=false timeout=45s baseUrl=http://127.0.0.1:8191",
            ]
        );
        assert_eq!(
            format_plugin_tasks_human(settings.as_object().unwrap()).unwrap(),
            format_task_captcha_settings(settings.as_object().unwrap())
        );

        let profile_settings = json!({
            "enabled": false,
            "proxySelection": { "mode": "profile", "proxyId": "corp" },
            "services": []
        });
        assert_eq!(
            format_task_captcha_settings(profile_settings.as_object().unwrap()),
            vec![
                "enabled:        disabled",
                "proxy mode:     profile",
                "proxy profile:  corp",
                "services:       (none)",
            ]
        );
        assert_eq!(
            format_plugin_tasks_human(profile_settings.as_object().unwrap()).unwrap(),
            format_task_captcha_settings(profile_settings.as_object().unwrap())
        );

        let system_settings = json!({
            "enabled": true,
            "proxySelection": { "mode": "system" },
            "services": []
        });
        assert_eq!(
            format_task_captcha_settings(system_settings.as_object().unwrap()),
            vec![
                "enabled:        enabled",
                "proxy mode:     system",
                "proxy profile:  -",
                "services:       (none)",
            ]
        );
        assert_eq!(
            format_plugin_tasks_human(system_settings.as_object().unwrap()).unwrap(),
            format_task_captcha_settings(system_settings.as_object().unwrap())
        );

        let ok_test = json!({
            "ok": true,
            "probeSkipped": false,
            "serviceId": "svc-1",
            "errorCode": null,
            "message": null,
            "balance": {
                "balance": 10.0,
                "quotaTotal": 100.5,
                "quotaUsed": 90.0,
                "dailyLimit": 50.0,
                "dailyUsed": 3.0
            }
        });
        assert_eq!(
            format_task_captcha_test(ok_test.as_object().unwrap()),
            vec![
                "ok:             yes",
                "service id:     svc-1",
                "balance:        10",
                "quota total:    100.5",
                "quota used:     90",
                "daily limit:    50",
                "daily used:     3",
            ]
        );
        assert_eq!(
            format_plugin_tasks_human(ok_test.as_object().unwrap()).unwrap(),
            format_task_captcha_test(ok_test.as_object().unwrap())
        );

        let skipped_test = json!({
            "ok": true,
            "probeSkipped": true,
            "serviceId": "svc-2",
            "errorCode": null,
            "message": "probe disabled",
            "balance": null
        });
        assert_eq!(
            format_task_captcha_test(skipped_test.as_object().unwrap()),
            vec![
                "ok:             yes",
                "service id:     svc-2",
                "probe:          probe skipped (template/JSONPath syntax validated)",
                "message:        probe disabled",
            ]
        );
        assert!(format_plugin_tasks_human(skipped_test.as_object().unwrap()).is_some());

        let failed_test = json!({
            "ok": false,
            "probeSkipped": false,
            "serviceId": "svc-1",
            "errorCode": "ERROR_ZERO_BALANCE",
            "message": "captcha account balance is insufficient",
            "balance": null
        });
        assert_eq!(
            format_task_captcha_test(failed_test.as_object().unwrap()),
            vec![
                "ok:             no",
                "service id:     svc-1",
                "message:        captcha account balance is insufficient",
                "error code:     ERROR_ZERO_BALANCE",
            ]
        );
        assert!(format_plugin_tasks_human(failed_test.as_object().unwrap()).is_some());
    }

    #[test]
    fn plugin_tasks_human_output_formats_scripts_tasks_and_notify() {
        let script = json!({
            "id": "demo-script",
            "name": "Demo script",
            "description": "Runs the demo",
            "version": "0.2.0",
            "enabled": true,
            "icon": "",
            "defaultSchedule": { "kind": "cron", "expr": "0 9 * * *", "timezone": "Asia/Shanghai" },
            "defaultTimeoutSecs": 30,
            "domains": ["example.com", "api.example.com"],
            "declaresNotify": true,
            "notifyAllowed": true,
            "fields": [{ "key": "account" }, { "key": "password" }],
            "actions": [{ "id": "refresh" }],
            "statusFields": [{ "key": "balance" }],
            "scriptBody": "run();\n",
            "createdAt": 0,
            "updatedAt": 0
        });
        let script_object = script.as_object().unwrap();
        assert!(is_task_script_record(script_object));
        assert_eq!(
            summarize_task_script(script_object),
            "demo-script  Demo script  v0.2.0  [enabled]  schedule=cron 0 9 * * * (Asia/Shanghai)  timeout=30s  domains=example.com,api.example.com  notify=allowed"
        );
        assert_eq!(
            format_task_script_detail(script_object),
            vec![
                "script:         demo-script  Demo script  v0.2.0  [enabled]  schedule=cron 0 9 * * * (Asia/Shanghai)  timeout=30s  domains=example.com,api.example.com  notify=allowed",
                "description:    Runs the demo",
                "fields:         account,password",
                "actions:        refresh",
                "status fields:  balance",
                "declares notify: yes",
                "script body:    7 bytes",
            ]
        );
        assert_eq!(summarize_item(&script), summarize_task_script(script_object));

        let disabled_script = json!({
            "id": "interval-script",
            "name": "interval-script",
            "version": "0.1.0",
            "enabled": false,
            "defaultSchedule": { "kind": "interval", "minutes": 15 },
            "defaultTimeoutSecs": 60,
            "domains": [],
            "notifyAllowed": false
        });
        assert_eq!(
            summarize_task_script(disabled_script.as_object().unwrap()),
            "interval-script  v0.1.0  [disabled]  schedule=every 15 min  timeout=60s  domains=-  notify=blocked"
        );

        let raw_script = "/* header */\nrun();\n";
        let parse_result = json!({
            "script": script,
            "rawScript": raw_script
        });
        let parse_lines = format_task_script_parse_result(parse_result.as_object().unwrap());
        assert!(parse_lines[0].contains("demo-script  Demo script"));
        assert_eq!(
            parse_lines.last().unwrap(),
            &format!("raw script:     {} bytes", raw_script.len())
        );
        assert!(format_plugin_tasks_human(parse_result.as_object().unwrap()).is_some());

        let task = json!({
            "id": "task-1",
            "name": "Demo task",
            "description": "Runs the demo",
            "scriptId": "demo-script",
            "runner": "sandbox",
            "schedule": { "kind": "cron", "expr": "*/5 * * * *" },
            "timeoutSecs": 45,
            "enabled": true,
            "notifyAllowed": false,
            "domains": ["example.com"],
            "values": { "count": 3 },
            "savedSecrets": { "TOKEN": true, "OLD": false },
            "lastStatus": "success",
            "lastMessage": "done",
            "lastError": null
        });
        let task_object = task.as_object().unwrap();
        assert!(is_task_view(task_object));
        assert_eq!(
            summarize_task_view(task_object),
            "task-1  Demo task  [enabled]  schedule=cron */5 * * * *  timeout=45s  domains=example.com  notify=blocked  script=demo-script  runner=sandbox  last=success  secrets=TOKEN"
        );
        assert_eq!(
            format_task_view_detail(task_object),
            vec![
                "task:           task-1  Demo task  [enabled]  schedule=cron */5 * * * *  timeout=45s  domains=example.com  notify=blocked  script=demo-script  runner=sandbox  last=success  secrets=TOKEN",
                "description:    Runs the demo",
                "values:         count",
                "secrets:        TOKEN",
                "last message:   done",
            ]
        );
        assert_eq!(summarize_item(&task), summarize_task_view(task_object));

        let retry_task = json!({
            "id": "task-2",
            "name": "Retry task",
            "schedule": { "kind": "cron", "expr": "10 8 * * *", "timezone": "Asia/Shanghai" },
            "timeoutSecs": 60,
            "enabled": true,
            "notifyAllowed": true,
            "notifyOnFailure": false,
            "maxRetries": 3,
            "retryDelayMinutes": 10,
            "consecutiveFailures": 2,
            "domains": [],
            "values": {},
            "savedSecrets": {},
            "lastStatus": "failed",
            "lastMessage": null,
            "lastError": "boom"
        });
        let retry_task_object = retry_task.as_object().unwrap();
        assert_eq!(
            summarize_task_view(retry_task_object),
            "task-2  Retry task  [enabled]  schedule=cron 10 8 * * * (Asia/Shanghai)  timeout=60s  domains=-  notify=allowed  last=failed"
        );
        assert_eq!(
            format_task_view_detail(retry_task_object),
            vec![
                "task:           task-2  Retry task  [enabled]  schedule=cron 10 8 * * * (Asia/Shanghai)  timeout=60s  domains=-  notify=allowed  last=failed",
                "failure alert:  no",
                "max retries:    3",
                "retry delay:    10 min",
                "consecutive:    2",
                "last error:     boom",
            ]
        );
        assert_eq!(
            summarize_item(&retry_task),
            summarize_task_view(retry_task_object)
        );

        let jitter_task = json!({
            "id": "task-3",
            "name": "Jitter task",
            "schedule": { "kind": "cron", "expr": "10 8 * * *", "timezone": "Asia/Shanghai" },
            "timeoutSecs": 60,
            "enabled": true,
            "notifyAllowed": true,
            "jitterMinutes": 10,
            "domains": [],
            "values": {},
            "savedSecrets": {}
        });
        let jitter_task_object = jitter_task.as_object().unwrap();
        assert_eq!(
            summarize_task_view(jitter_task_object),
            "task-3  Jitter task  [enabled]  schedule=cron 10 8 * * * (Asia/Shanghai) ±10m  timeout=60s  domains=-  notify=allowed"
        );
        assert_eq!(
            format_task_view_detail(jitter_task_object),
            vec![
                "task:           task-3  Jitter task  [enabled]  schedule=cron 10 8 * * * (Asia/Shanghai) ±10m  timeout=60s  domains=-  notify=allowed",
                "jitter:         ±10 min",
            ]
        );

        // `jitterMinutes = 0` runs on time and stays out of the summary and detail.
        let zero_jitter_task = json!({
            "id": "task-4",
            "name": "On-time task",
            "schedule": { "kind": "interval", "minutes": 30 },
            "timeoutSecs": 60,
            "enabled": true,
            "notifyAllowed": true,
            "jitterMinutes": 0,
            "domains": [],
            "values": {},
            "savedSecrets": {}
        });
        let zero_jitter_object = zero_jitter_task.as_object().unwrap();
        assert_eq!(
            summarize_task_view(zero_jitter_object),
            "task-4  On-time task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed"
        );
        assert_eq!(
            format_task_view_detail(zero_jitter_object),
            vec![
                "task:           task-4  On-time task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed",
            ]
        );

        let proxy_task = json!({
            "id": "task-5",
            "name": "Proxy task",
            "schedule": { "kind": "interval", "minutes": 30 },
            "timeoutSecs": 60,
            "enabled": true,
            "notifyAllowed": true,
            "proxySelection": { "mode": "profile", "proxyId": "office" },
            "domains": [],
            "values": {},
            "savedSecrets": {}
        });
        let proxy_task_object = proxy_task.as_object().unwrap();
        assert_eq!(
            summarize_task_view(proxy_task_object),
            "task-5  Proxy task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed  proxy=profile:office"
        );
        assert_eq!(
            format_task_view_detail(proxy_task_object),
            vec![
                "task:           task-5  Proxy task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed  proxy=profile:office",
                "proxy:          profile:office",
            ]
        );

        // Inherit stays out of the summary and detail output.
        let inherit_task = json!({
            "id": "task-6",
            "name": "Inherit task",
            "schedule": { "kind": "interval", "minutes": 30 },
            "timeoutSecs": 60,
            "enabled": true,
            "notifyAllowed": true,
            "proxySelection": { "mode": "inherit" },
            "domains": [],
            "values": {},
            "savedSecrets": {}
        });
        let inherit_object = inherit_task.as_object().unwrap();
        assert_eq!(
            summarize_task_view(inherit_object),
            "task-6  Inherit task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed"
        );
        assert_eq!(
            format_task_view_detail(inherit_object),
            vec!["task:           task-6  Inherit task  [enabled]  schedule=every 30 min  timeout=60s  domains=-  notify=allowed"]
        );

        let outcome = json!({
            "outcome": {
                "success": true,
                "status": "success",
                "durationMs": 42,
                "message": "ok",
                "error": null,
                "output": "hello world"
            },
            "task": task
        });
        assert_eq!(
            format_task_outcome_result(outcome.as_object().unwrap()),
            vec![
                "status:         success",
                "success:        yes",
                "duration:       42ms",
                "message:        ok",
                "error:          -",
                "output:         hello world",
                "task:           task-1  Demo task  [enabled]  schedule=cron */5 * * * *  timeout=45s  domains=example.com  notify=blocked  script=demo-script  runner=sandbox  last=success  secrets=TOKEN",
            ]
        );
        let preview_outcome = json!({
            "outcome": {
                "success": false,
                "status": "failed",
                "durationMs": 7,
                "error": "boom",
                "output": ""
            },
            "storage": { "session": "abc" }
        });
        assert_eq!(
            format_task_outcome_result(preview_outcome.as_object().unwrap()),
            vec![
                "status:         failed",
                "success:        no",
                "duration:       7ms",
                "message:        -",
                "error:          boom",
                "output:         -",
                "storage keys:   session",
            ]
        );
        assert!(format_plugin_tasks_human(outcome.as_object().unwrap()).is_some());

        let cron_preview = json!({
            "valid": true,
            "nextRuns": [1767225600000i64, 1767312000000i64],
            "error": null
        });
        assert_eq!(
            format_task_cron_preview(cron_preview.as_object().unwrap()),
            vec![
                "valid:          yes",
                "next runs:",
                "  1767225600000",
                "  1767312000000",
            ]
        );
        let invalid_preview = json!({
            "valid": false,
            "nextRuns": [],
            "error": "Cron schedule must have exactly 5 fields"
        });
        assert_eq!(
            format_task_cron_preview(invalid_preview.as_object().unwrap()),
            vec![
                "valid:          no",
                "error:          Cron schedule must have exactly 5 fields",
                "next runs:      (none)",
            ]
        );

        let notify_settings = json!({
            "desktop": { "enabled": true },
            "channels": [
                {
                    "id": "ch-webhook",
                    "kind": "webhook",
                    "name": "Hooks",
                    "enabled": true,
                    "url": "https://hooks.example.com/x",
                    "hasSecret": true,
                    "hasHeaders": true,
                    "headerNames": ["Authorization"],
                    "chatId": "",
                    "apiBase": "https://api.telegram.org",
                    "hasBotToken": false,
                    "serverUrl": "https://api.day.app",
                    "group": "",
                    "sound": "",
                    "hasDeviceKey": false
                },
                {
                    "id": "ch-tg",
                    "kind": "telegram",
                    "name": "Telegram",
                    "enabled": false,
                    "url": "",
                    "hasSecret": false,
                    "hasHeaders": false,
                    "headerNames": [],
                    "chatId": "12345",
                    "apiBase": "https://api.telegram.org",
                    "hasBotToken": true,
                    "serverUrl": "https://api.day.app",
                    "group": "",
                    "sound": "",
                    "hasDeviceKey": false
                }
            ]
        });
        assert_eq!(
            format_task_notify_settings(notify_settings.as_object().unwrap()),
            vec![
                "desktop:        enabled",
                "channels:       2",
                "  ch-webhook  webhook  Hooks  [enabled]  hasSecret=yes  hasHeaders=yes  hasBotToken=no  hasDeviceKey=no  headerNames=Authorization  url=https://hooks.example.com/x",
                "  ch-tg  telegram  Telegram  [disabled]  hasSecret=no  hasHeaders=no  hasBotToken=yes  hasDeviceKey=no  chatId=12345",
            ]
        );
        assert!(format_plugin_tasks_human(notify_settings.as_object().unwrap()).is_some());
        let wecom_channel = json!({
            "id": "ch-wecom",
            "kind": "wecom",
            "name": "WeCom",
            "enabled": true,
            "messageFormat": "text",
            "stripMarkdown": false,
            "url": "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=x",
            "hasSecret": false,
            "hasHeaders": false,
            "headerNames": [],
            "chatId": "",
            "apiBase": "",
            "hasBotToken": false,
            "serverUrl": "",
            "group": "",
            "sound": "",
            "hasDeviceKey": false
        });
        assert_eq!(
            summarize_task_notify_channel(wecom_channel.as_object().unwrap()),
            "  ch-wecom  wecom  WeCom  [enabled]  hasSecret=no  hasHeaders=no  hasBotToken=no  hasDeviceKey=no  format=text  stripMarkdown=no  url=https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=x"
        );
        let dingtalk_channel = json!({
            "id": "ch-ding",
            "kind": "dingtalk",
            "name": "DingTalk",
            "enabled": true,
            "messageFormat": "markdown",
            "stripMarkdown": true,
            "url": "https://oapi.dingtalk.com/robot/send?access_token=x",
            "hasSecret": true,
            "hasHeaders": false,
            "headerNames": [],
            "chatId": "",
            "apiBase": "",
            "hasBotToken": false,
            "serverUrl": "",
            "group": "",
            "sound": "",
            "hasDeviceKey": false
        });
        assert_eq!(
            summarize_task_notify_channel(dingtalk_channel.as_object().unwrap()),
            "  ch-ding  dingtalk  DingTalk  [enabled]  hasSecret=yes  hasHeaders=no  hasBotToken=no  hasDeviceKey=no  format=markdown  url=https://oapi.dingtalk.com/robot/send?access_token=x"
        );
        let dingtalk_text_channel = json!({
            "id": "ch-ding-text",
            "kind": "dingtalk",
            "name": "DingTalk text",
            "enabled": true,
            "messageFormat": "text",
            "stripMarkdown": true,
            "url": "https://oapi.dingtalk.com/robot/send?access_token=x",
            "hasSecret": false,
            "hasHeaders": false,
            "headerNames": [],
            "chatId": "",
            "apiBase": "",
            "hasBotToken": false,
            "serverUrl": "",
            "group": "",
            "sound": "",
            "hasDeviceKey": false
        });
        assert_eq!(
            summarize_task_notify_channel(dingtalk_text_channel.as_object().unwrap()),
            "  ch-ding-text  dingtalk  DingTalk text  [enabled]  hasSecret=no  hasHeaders=no  hasBotToken=no  hasDeviceKey=no  format=text  stripMarkdown=yes  url=https://oapi.dingtalk.com/robot/send?access_token=x"
        );
        // Non-chat-bot channels do not show a message format.
        let webhook_channel = json!({
            "id": "ch-webhook-2",
            "kind": "webhook",
            "name": "Hooks",
            "enabled": true,
            "messageFormat": "text",
            "url": "https://hooks.example.com/y",
            "hasSecret": false,
            "hasHeaders": false,
            "headerNames": [],
            "chatId": "",
            "apiBase": "",
            "hasBotToken": false,
            "serverUrl": "",
            "group": "",
            "sound": "",
            "hasDeviceKey": false
        });
        assert_eq!(
            summarize_task_notify_channel(webhook_channel.as_object().unwrap()),
            "  ch-webhook-2  webhook  Hooks  [enabled]  hasSecret=no  hasHeaders=no  hasBotToken=no  hasDeviceKey=no  url=https://hooks.example.com/y"
        );
        let empty_notify = json!({ "desktop": { "enabled": false }, "channels": [] });
        assert_eq!(
            format_task_notify_settings(empty_notify.as_object().unwrap()),
            vec!["desktop:        disabled", "channels:       0", "  (none)"]
        );

        let notify_test = json!({
            "channel": "telegram",
            "ok": true,
            "message": "Test notification sent"
        });
        assert_eq!(
            format_task_notify_test(notify_test.as_object().unwrap()),
            vec![
                "channel:        telegram",
                "ok:             yes",
                "message:        Test notification sent",
            ]
        );
        assert!(format_plugin_tasks_human(notify_test.as_object().unwrap()).is_some());

        let export = json!({
            "filename": "demo.task.js",
            "content": "/* header */\nrun();\n"
        });
        assert_eq!(
            task_export_content(export.as_object().unwrap()),
            Some("/* header */\nrun();\n")
        );
        assert_eq!(task_export_content(script_object), None);

        let exported_marker = json!({
            "exportedPath": "/tmp/demo.task.js",
            "bytes": 21
        });
        assert_eq!(
            format_plugin_tasks_human(exported_marker.as_object().unwrap()).unwrap(),
            vec!["exported:       /tmp/demo.task.js (21 bytes)"]
        );

        assert!(format_plugin_tasks_human(
            json!({ "name": "unrelated" }).as_object().unwrap()
        )
        .is_none());
    }

    #[test]
    fn plugin_notify_send_and_page_policy_human_output_is_readable() {
        let sent = json!({
            "sent": true,
            "channels": ["webhook", "telegram"],
            "errors": []
        });
        assert_eq!(
            format_task_notify_send(sent.as_object().unwrap()),
            vec!["sent:           yes", "channels:       webhook, telegram"]
        );
        assert_eq!(
            format_plugin_tasks_human(sent.as_object().unwrap()).unwrap(),
            format_task_notify_send(sent.as_object().unwrap())
        );

        let partial = json!({
            "sent": true,
            "channels": ["webhook", "telegram"],
            "errors": ["telegram: 400 Bad Request"]
        });
        assert_eq!(
            format_task_notify_send(partial.as_object().unwrap()),
            vec![
                "sent:           yes",
                "channels:       webhook, telegram",
                "errors:         1",
                "  telegram: 400 Bad Request",
            ]
        );

        let failed = json!({
            "sent": false,
            "channels": [],
            "errors": ["webhook: connection refused"]
        });
        assert_eq!(
            format_task_notify_send(failed.as_object().unwrap()),
            vec![
                "sent:           no",
                "errors:         1",
                "  webhook: connection refused",
            ]
        );

        let unconfigured = json!({
            "sent": false,
            "channels": [],
            "errors": []
        });
        assert_eq!(
            format_task_notify_send(unconfigured.as_object().unwrap()),
            vec![
                "sent:           no",
                "note:           no notification channels are configured or enabled",
            ]
        );

        let policy = json!({
            "pluginId": "demo-plugin",
            "pageCsp": {
                "scriptSrc": ["'self'", "https://cdn.example.com"],
                "connectSrc": ["https://api.example.com"],
                "imgSrc": [],
                "frameSrc": []
            },
            "hasDeclaredPageCsp": true,
            "allowExternalCsp": true,
            "allowSameOrigin": false,
            "effectiveAllowSameOrigin": false,
            "isolatedOrigin": true,
            "isolatedOriginReason": "page declares no CSP"
        });
        assert_eq!(
            format_plugin_page_policy(policy.as_object().unwrap()),
            vec![
                "plugin:                 demo-plugin",
                "external csp:           yes",
                "same origin:            no",
                "effective same origin:  no",
                "isolated origin:        yes",
                "isolated reason:        page declares no CSP",
                "declared CSP:           yes",
                "  script-src: 'self', https://cdn.example.com",
                "  connect-src: https://api.example.com",
            ]
        );
        assert_eq!(
            format_plugin_ops_human(policy.as_object().unwrap()).unwrap(),
            format_plugin_page_policy(policy.as_object().unwrap())
        );

        let no_csp = json!({
            "pluginId": "demo-plugin",
            "pageCsp": { "scriptSrc": [], "connectSrc": [], "imgSrc": [], "frameSrc": [] },
            "hasDeclaredPageCsp": false,
            "allowExternalCsp": false,
            "allowSameOrigin": false,
            "effectiveAllowSameOrigin": false,
            "isolatedOrigin": true,
            "isolatedOriginReason": ""
        });
        assert_eq!(
            format_plugin_page_policy(no_csp.as_object().unwrap()),
            vec![
                "plugin:                 demo-plugin",
                "external csp:           no",
                "same origin:            no",
                "effective same origin:  no",
                "isolated origin:        yes",
                "isolated reason:        -",
                "declared CSP:           none",
            ]
        );
        assert!(format_plugin_tasks_human(no_csp.as_object().unwrap()).is_none());
    }

    fn parse_plugin_rate_limit_command(args: &[&str]) -> PluginRateLimitCommand {
        let cli = Cli::try_parse_from(
            std::iter::once("aitoolbox")
                .chain(["plugin", "rate-limit"].iter().copied())
                .chain(args.iter().copied()),
        )
        .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
        match cli.command {
            Command::Plugin {
                command:
                    PluginCommand::RateLimit {
                        command,
                    },
            } => command,
            other => panic!("expected `plugin rate-limit`, got {other:?}"),
        }
    }

    #[test]
    fn plugin_rate_limit_requests_use_expected_methods_paths_and_bodies() {
        let list_response = json!({ "statuses": {} });
        let (value, request) = run_plugin_mock(&["rate-limit", "list"], list_response.clone());
        assert_eq!(value, list_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/rate-limits");
        assert_eq!(body, Value::Null);

        let status_response = json!({
            "channelId": "custom-1",
            "config": { "rpm": 60 },
            "exhausted": false,
            "overall": null,
            "subjects": []
        });
        let (value, request) = run_plugin_mock(
            &["rate-limit", "get", "custom-1"],
            status_response.clone(),
        );
        assert_eq!(value, status_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1");
        assert_eq!(body, Value::Null);

        let set_response = json!({ "channelId": "custom-1", "rateLimit": { "rpm": 60 } });
        let (value, request) = run_plugin_mock(
            &[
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
            ],
            set_response.clone(),
        );
        assert_eq!(value, set_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1");
        assert_eq!(
            body,
            json!({
                "scope": "per_credential",
                "windowMode": "sliding",
                "rpm": 60,
                "rph": 1000,
                "rpd": 10000,
                "tpm": 200000,
                "maxConcurrent": 4,
                "queueSize": 8,
                "queueTimeoutMs": 30000
            })
        );

        let model_rules_response = json!({
            "channelId": "custom-1",
            "rateLimit": {
                "rpm": 60,
                "modelRules": [{ "modelIds": ["gpt-4", "claude-opus-4-6"], "rpm": 5 }]
            }
        });
        let (value, request) = run_plugin_mock(
            &[
                "rate-limit",
                "set",
                "custom-1",
                "--rpm",
                "60",
                "--model-rules-json",
                r#"[{"modelIds":["gpt-4","claude-opus-4-6"],"rpm":5}]"#,
            ],
            model_rules_response.clone(),
        );
        assert_eq!(value, model_rules_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1");
        assert_eq!(
            body,
            json!({
                "rpm": 60,
                "modelRules": [{ "modelIds": ["gpt-4", "claude-opus-4-6"], "rpm": 5 }]
            })
        );

        let clear_response = json!({ "channelId": "custom-1", "rateLimit": null });
        let (value, request) = run_plugin_mock(
            &["rate-limit", "set", "custom-1", "--clear"],
            clear_response.clone(),
        );
        assert_eq!(value, clear_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1");
        assert_eq!(body, Value::Null);

        let reset_response = json!({ "channelId": "custom-1", "reset": true });
        let (value, request) = run_plugin_mock(
            &["rate-limit", "reset", "custom-1"],
            reset_response.clone(),
        );
        assert_eq!(value, reset_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1/reset");
        assert_eq!(body, json!({}));

        let (value, request) = run_plugin_mock(
            &["rate-limit", "reset", "custom-1", "--subject", "acct:demo"],
            reset_response.clone(),
        );
        assert_eq!(value, reset_response);
        let (method, path, body) = parse_mock_request(&request);
        assert_eq!(method, "POST");
        assert_eq!(path, "/v1/plugins/rate-limits/custom-1/reset");
        assert_eq!(body, json!({ "subjectKey": "acct:demo" }));

        let (_, request) = run_plugin_mock(
            &["rate-limit", "get", "custom/a b"],
            json!({ "channelId": "custom/a b", "exhausted": false, "subjects": [] }),
        );
        let (method, path, _) = parse_mock_request(&request);
        assert_eq!(method, "GET");
        assert_eq!(path, "/v1/plugins/rate-limits/custom%2Fa%20b");
    }

    #[test]
    fn plugin_rate_limit_validation_rejects_blank_and_missing_flags_locally() {
        for args in [
            vec!["get", "  "],
            vec!["reset", ""],
            vec!["reset", "custom-1", "--subject", "  "],
            vec!["set", "custom-1"],
            vec!["set", "custom-1", "--scope", "global"],
            vec!["set", "custom-1", "--window-mode", "rolling"],
            vec!["set", "custom-1", "--model-rules-json", ""],
            vec!["set", "custom-1", "--model-rules-json", "{}"],
            vec!["set", "custom-1", "--model-rules-json", "not-json"],
            vec!["set", "  ", "--clear"],
        ] {
            let command = parse_plugin_rate_limit_command(&args);
            let error = validate_plugin_rate_limit_command(&command).unwrap_err();
            assert!(matches!(error, Failure::Usage(_)), "{args:?}: {error:?}");
        }
        for args in [
            vec!["list"],
            vec!["get", "custom-1"],
            vec!["reset", "custom-1"],
            vec!["reset", "custom-1", "--subject", "acct:demo"],
            vec!["set", "custom-1", "--clear"],
            vec!["set", "custom-1", "--rpm", "10"],
            vec!["set", "custom-1", "--scope", "per_credential", "--max-concurrent", "2"],
            vec![
                "set",
                "custom-1",
                "--model-rules-json",
                r#"[{"modelIds":["gpt-4","claude-opus-4-6"],"rpm":5}]"#,
            ],
            vec!["set", "custom-1", "--rpm", "10", "--model-rules-json", "[]"],
        ] {
            let command = parse_plugin_rate_limit_command(&args);
            validate_plugin_rate_limit_command(&command).unwrap_or_else(|error| {
                panic!("{args:?} should validate: {error:?}")
            });
        }
    }

    #[test]
    fn plugin_rate_limit_human_output_lists_model_rules_and_statuses() {
        let status = json!({
            "channelId": "custom-1",
            "config": {
                "scope": "channel",
                "windowMode": "fixed",
                "rpm": 60,
                "modelRules": [
                    {
                        "modelIds": ["gpt-4"],
                        "scope": "per_credential",
                        "windowMode": "sliding",
                        "rpm": 5,
                        "maxConcurrent": 2
                    },
                    {
                        "modelIds": ["gpt-5.4", "claude-opus-4-6"],
                        "scope": "channel",
                        "windowMode": "fixed",
                        "rpm": 10
                    }
                ]
            },
            "exhausted": false,
            "overall": {
                "subjectKey": "",
                "exhausted": false,
                "rpm": { "current": 1, "limit": 60 }
            },
            "subjects": [],
            "models": [
                {
                    "modelId": "gpt-4",
                    "scope": "per_credential",
                    "windowMode": "sliding",
                    "exhausted": false,
                    "overall": null,
                    "subjects": [
                        {
                            "subjectKey": "model:gpt-4|acct:demo",
                            "label": "Demo",
                            "exhausted": true,
                            "rpm": { "current": 5, "limit": 5 }
                        }
                    ]
                }
            ]
        });
        let lines = format_rate_limit_human(status.as_object().unwrap()).expect("status lines");
        let text = lines.join("\n");
        assert!(text.contains("channel:        custom-1  [available]"), "{text}");
        assert!(text.contains("config:         rpm=60 (scope=channel, window=fixed)"), "{text}");
        assert!(
            text.contains("model gpt-4: rpm=5 maxConcurrent=2 (scope=per_credential, window=sliding)"),
            "{text}"
        );
        assert!(
            text.contains(
                "model gpt-5.4, claude-opus-4-6: rpm=10 (scope=channel, window=fixed)"
            ),
            "{text}"
        );
        assert!(text.contains("overall:        channel: rpm=1/60"), "{text}");
        assert!(
            text.contains("model gpt-4: available (scope=per_credential, window=sliding)"),
            "{text}"
        );
        assert!(
            text.contains("subject:    model:gpt-4|acct:demo (Demo): rpm=5/5 [exhausted]"),
            "{text}"
        );

        let list = json!({ "statuses": { "custom-1": status } });
        let lines = format_rate_limit_human(list.as_object().unwrap()).expect("list lines");
        assert!(lines
            .iter()
            .any(|line| line.contains("model gpt-4: available")));

        let set = json!({ "channelId": "custom-1", "rateLimit": status["config"].clone() });
        let lines = format_rate_limit_human(set.as_object().unwrap()).expect("set lines");
        let text = lines.join("\n");
        assert!(text.contains("rate limit: rpm=60 (scope=channel, window=fixed)"), "{text}");
        assert!(
            text.contains("model gpt-4: rpm=5 maxConcurrent=2 (scope=per_credential, window=sliding)"),
            "{text}"
        );
    }

    #[test]
    fn api_key_access_body_flags_apply_expiry_and_model_allowlist() {
        let no_limits = ApiKeyLimitArgs::default();
        let models = vec![" gpt-4o ".to_string(), "Claude-*".to_string()];
        let access = ApiKeyAccessArgs {
            expires_at: Some(" 2027-01-01T00:00:00Z "),
            allowed_models: &models,
            clear_expires_at: false,
            clear_allowed_models: false,
        };
        let body = api_key_create_body_with_access(
            "Trial",
            None,
            None,
            &[],
            None,
            &[],
            &[],
            false,
            &no_limits,
            &access,
        );
        assert_eq!(
            body,
            json!({
                "name": "Trial",
                "enabled": true,
                "expiresAt": "2027-01-01T00:00:00Z",
                "allowedModels": ["gpt-4o", "Claude-*"],
            })
        );

        // Update: omitted access flags send nothing; clear flags send "" and [].
        let body = api_key_update_body_with_access(
            None,
            None,
            None,
            &[],
            false,
            None,
            &[],
            false,
            &[],
            false,
            &no_limits,
            false,
            false,
            false,
            &ApiKeyAccessArgs::default(),
        )
        .unwrap_err();
        assert_eq!(body.exit_code(), 2);
        let Failure::Usage(message) = body else {
            panic!("expected usage error");
        };
        for flag in ["--expires-at", "--clear-expires-at", "--allowed-models", "--clear-allowed-models"] {
            assert!(message.contains(flag), "{flag}: {message}");
        }

        let clear = ApiKeyAccessArgs {
            expires_at: None,
            allowed_models: &[],
            clear_expires_at: true,
            clear_allowed_models: true,
        };
        let body = api_key_update_body_with_access(
            None,
            None,
            None,
            &[],
            false,
            None,
            &[],
            false,
            &[],
            false,
            &no_limits,
            false,
            false,
            false,
            &clear,
        )
        .unwrap();
        assert_eq!(body, json!({ "expiresAt": "", "allowedModels": [] }));

        // Blank expires-at and allowed-models entries are rejected locally.
        assert!(validate_api_key_access_flags(Some("  "), &[]).is_err());
        assert!(validate_api_key_access_flags(None, &["".to_string()]).is_err());
        assert!(validate_api_key_access_flags(
            Some("2027-01-01T00:00:00Z"),
            &["gpt-4o".to_string()]
        )
        .is_ok());
    }

    #[test]
    fn ui_storage_commands_parse_with_alias_and_flags() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "ui-storage",
            "list",
            "--prefix",
            "aitoolbox:table",
            "--keys-only",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::List {
                    prefix: Some(ref prefix),
                    keys_only: true,
                }
            } if prefix == "aitoolbox:table"
        ));

        // The `local-storage` alias resolves to the same command tree.
        let parsed =
            Cli::try_parse_from(["aitoolbox", "local-storage", "get", "table:widths"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Get { ref key }
            } if key == "table:widths"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "ui-storage",
            "set",
            "k",
            "--json-value",
            "{\"a\":1}",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Set {
                    ref key,
                    value: None,
                    value_stdin: false,
                    json_value: Some(ref json_value),
                }
            } if key == "k" && json_value == "{\"a\":1}"
        ));

        // Values that start with `-` are accepted after `allow_hyphen_values`.
        let parsed =
            Cli::try_parse_from(["aitoolbox", "ui-storage", "set", "k", "--value", "-1"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Set {
                    value: Some(ref value),
                    ..
                }
            } if value == "-1"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "ui-storage", "set", "k", "--value-stdin"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Set {
                    value_stdin: true,
                    ..
                }
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "ui-storage", "delete", "k"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Delete { .. }
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "ui-storage", "clear", "--all"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Clear {
                    prefix: None,
                    all: true,
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "ui-storage",
            "clear",
            "--prefix",
            "aitoolbox:table:",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::UiStorage {
                command: UiStorageCommand::Clear {
                    prefix: Some(ref prefix),
                    all: false,
                }
            } if prefix == "aitoolbox:table:"
        ));

        // Value sources and clear targets are mutually exclusive at parse time.
        for args in [
            vec![
                "aitoolbox",
                "ui-storage",
                "set",
                "k",
                "--value",
                "a",
                "--value-stdin",
            ],
            vec![
                "aitoolbox",
                "ui-storage",
                "set",
                "k",
                "--value",
                "a",
                "--json-value",
                "1",
            ],
            vec![
                "aitoolbox",
                "ui-storage",
                "set",
                "k",
                "--value-stdin",
                "--json-value",
                "1",
            ],
            vec!["aitoolbox", "ui-storage", "clear", "--prefix", "a", "--all"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn ui_storage_request_paths_encode_queries() {
        assert_eq!(ui_storage_list_path(None, false), "/v1/ui/storage");
        assert_eq!(ui_storage_list_path(Some(""), false), "/v1/ui/storage");
        assert_eq!(
            ui_storage_list_path(Some("aitoolbox:table"), false),
            "/v1/ui/storage?prefix=aitoolbox%3Atable"
        );
        assert_eq!(
            ui_storage_list_path(None, true),
            "/v1/ui/storage?keysOnly=true"
        );
        assert_eq!(
            ui_storage_list_path(Some("a b/c"), true),
            "/v1/ui/storage?prefix=a%20b%2Fc&keysOnly=true"
        );
        assert_eq!(
            ui_storage_item_path("a b&c=d"),
            "/v1/ui/storage/item?key=a%20b%26c%3Dd"
        );
    }

    #[test]
    fn ui_storage_builds_requests_for_every_subcommand() {
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::List {
                    prefix: Some("aitoolbox:".to_string()),
                    keys_only: true,
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Get,
                path: "/v1/ui/storage?prefix=aitoolbox%3A&keysOnly=true".to_string(),
                body: None,
            }
        );
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::Get {
                    key: "table widths".to_string(),
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Get,
                path: "/v1/ui/storage/item?key=table%20widths".to_string(),
                body: None,
            }
        );
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::Delete {
                    key: "table widths".to_string(),
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Delete,
                path: "/v1/ui/storage/item?key=table%20widths".to_string(),
                body: None,
            }
        );
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::Set {
                    key: "layout".to_string(),
                    value: Some("{}".to_string()),
                    value_stdin: false,
                    json_value: None,
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Put,
                path: "/v1/ui/storage/item".to_string(),
                body: Some(json!({ "key": "layout", "value": "{}" })),
            }
        );
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::Clear {
                    prefix: Some("aitoolbox:table:".to_string()),
                    all: false,
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Post,
                path: "/v1/ui/storage/clear".to_string(),
                body: Some(json!({ "prefix": "aitoolbox:table:" })),
            }
        );
        assert_eq!(
            build_ui_storage_request(
                &UiStorageCommand::Clear {
                    prefix: None,
                    all: true,
                },
                None,
            )
            .unwrap(),
            UiStorageRequest {
                method: Method::Post,
                path: "/v1/ui/storage/clear".to_string(),
                body: Some(json!({ "all": true })),
            }
        );
    }

    #[test]
    fn ui_storage_set_requires_exactly_one_value_source() {
        let missing = UiStorageCommand::Set {
            key: "k".to_string(),
            value: None,
            value_stdin: false,
            json_value: None,
        };
        let error = build_ui_storage_request(&missing, None).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let Failure::Usage(message) = error else {
            panic!("expected usage error");
        };
        assert!(message.contains("--value"), "{message}");
        assert!(message.contains("--value-stdin"), "{message}");
        assert!(message.contains("--json-value"), "{message}");

        let multiple = UiStorageCommand::Set {
            key: "k".to_string(),
            value: Some("a".to_string()),
            value_stdin: false,
            json_value: Some("1".to_string()),
        };
        assert_eq!(
            build_ui_storage_request(&multiple, None)
                .unwrap_err()
                .exit_code(),
            2
        );

        // --value-stdin resolves the already-normalized stdin value.
        let stdin = UiStorageCommand::Set {
            key: "k".to_string(),
            value: None,
            value_stdin: true,
            json_value: None,
        };
        let request = build_ui_storage_request(&stdin, Some("line1\nline2")).unwrap();
        assert_eq!(
            request.body,
            Some(json!({ "key": "k", "value": "line1\nline2" }))
        );
        assert_eq!(
            build_ui_storage_request(&stdin, None)
                .unwrap_err()
                .exit_code(),
            2
        );

        assert_eq!(normalize_ui_storage_stdin("value\r\n"), "value");
        assert_eq!(
            normalize_ui_storage_stdin("line1\nline2\n\n"),
            "line1\nline2"
        );
        assert_eq!(
            normalize_ui_storage_stdin("no trailing newline"),
            "no trailing newline"
        );
        assert_eq!(normalize_ui_storage_stdin(""), "");
    }

    #[test]
    fn ui_storage_json_value_is_validated_and_compacted() {
        assert_eq!(
            resolve_ui_storage_json_value(" { \"b\" : 2, \"a\" : [1, 2] } ").unwrap(),
            "{\"a\":[1,2],\"b\":2}"
        );
        assert_eq!(
            resolve_ui_storage_json_value("\"hello\"").unwrap(),
            "\"hello\""
        );
        assert_eq!(resolve_ui_storage_json_value("true").unwrap(), "true");
        assert_eq!(resolve_ui_storage_json_value("null").unwrap(), "null");

        for invalid in ["{bad", "", "1 2"] {
            let error = resolve_ui_storage_json_value(invalid).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{invalid}");
            let Failure::Usage(message) = error else {
                panic!("expected usage error");
            };
            assert!(message.contains("--json-value"), "{message}");
        }

        let command = UiStorageCommand::Set {
            key: "layout".to_string(),
            value: None,
            value_stdin: false,
            json_value: Some("{\"cols\":[200,120]}".to_string()),
        };
        let request = build_ui_storage_request(&command, None).unwrap();
        assert_eq!(
            request.body,
            Some(json!({ "key": "layout", "value": "{\"cols\":[200,120]}" }))
        );
    }

    #[test]
    fn ui_storage_rejects_empty_keys_and_ambiguous_clear_targets() {
        for command in [
            UiStorageCommand::Get { key: String::new() },
            UiStorageCommand::Delete { key: String::new() },
            UiStorageCommand::Set {
                key: String::new(),
                value: Some("x".to_string()),
                value_stdin: false,
                json_value: None,
            },
        ] {
            assert_eq!(
                build_ui_storage_request(&command, None)
                    .unwrap_err()
                    .exit_code(),
                2,
                "{command:?}"
            );
        }

        for command in [
            UiStorageCommand::Clear {
                prefix: None,
                all: false,
            },
            UiStorageCommand::Clear {
                prefix: Some("x".to_string()),
                all: true,
            },
            UiStorageCommand::Clear {
                prefix: Some(String::new()),
                all: false,
            },
        ] {
            assert_eq!(
                build_ui_storage_request(&command, None)
                    .unwrap_err()
                    .exit_code(),
                2,
                "{command:?}"
            );
        }

        // Keys and prefixes are opaque: surrounding whitespace is preserved.
        let request = build_ui_storage_request(
            &UiStorageCommand::Get {
                key: " my key ".to_string(),
            },
            None,
        )
        .unwrap();
        assert_eq!(request.path, "/v1/ui/storage/item?key=%20my%20key%20");
        let request = build_ui_storage_request(
            &UiStorageCommand::Clear {
                prefix: Some("   ".to_string()),
                all: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(request.body, Some(json!({ "prefix": "   " })));
    }

    #[test]
    fn ui_storage_rejects_invalid_input_before_connecting() {
        let cli = Cli {
            json: false,
            timeout: 120,
            control_file: Some(std::path::PathBuf::from("/nonexistent/control.json")),
            command: Command::UiStorage {
                command: UiStorageCommand::List {
                    prefix: None,
                    keys_only: false,
                },
            },
        };
        let error = run_ui_storage(
            &cli,
            &UiStorageCommand::Set {
                key: "k".to_string(),
                value: None,
                value_stdin: false,
                json_value: Some("{bad".to_string()),
            },
        )
        .expect_err("invalid JSON must be rejected locally");
        assert_eq!(error.exit_code(), 2);
        assert_eq!(error.code(), "usage_error");
    }

    #[test]
    fn ui_storage_formats_human_output_for_every_subcommand() {
        let empty = json!({ "count": 0, "items": [] });
        assert_eq!(
            format_ui_storage_list(empty.as_object().unwrap()),
            vec!["(no localStorage keys)".to_string()]
        );

        let long_value = "x".repeat(UI_STORAGE_PREVIEW_MAX_CHARS + 5);
        let list = json!({
            "count": 3,
            "items": [
                { "key": "a", "sizeBytes": 5, "value": "hello" },
                { "key": "b", "sizeBytes": 7, "value": "one\ntwo" },
                { "key": "c", "sizeBytes": long_value.len(), "value": long_value },
            ]
        });
        let lines = format_ui_storage_list(list.as_object().unwrap());
        assert_eq!(lines[0], "a  5 B  hello");
        assert_eq!(lines[1], "b  7 B  one\\ntwo");
        assert_eq!(
            lines[2],
            format!(
                "c  {} B  {}...",
                long_value.len(),
                "x".repeat(UI_STORAGE_PREVIEW_MAX_CHARS)
            )
        );

        let keys_only = json!({
            "count": 1,
            "items": [{ "key": "a", "sizeBytes": 5 }]
        });
        assert_eq!(
            format_ui_storage_list(keys_only.as_object().unwrap()),
            vec!["a  5 B".to_string()]
        );

        let item = json!({
            "key": "layout",
            "exists": true,
            "value": "{\"cols\":[200,120]}",
            "sizeBytes": 17
        });
        assert_eq!(
            format_ui_storage_item(item.as_object().unwrap()),
            vec![
                "key:            layout".to_string(),
                "exists:         yes".to_string(),
                "size bytes:     17".to_string(),
                "value:          {\"cols\":[200,120]}".to_string(),
            ]
        );

        let missing = json!({ "key": "layout", "exists": false, "value": null, "sizeBytes": 0 });
        assert_eq!(
            format_ui_storage_item(missing.as_object().unwrap())[3],
            "value:          (none)"
        );

        let set = json!({ "key": "layout", "sizeBytes": 2, "previousExists": true });
        assert_eq!(
            format_ui_storage_set_result(set.as_object().unwrap()),
            vec![
                "key:            layout".to_string(),
                "size bytes:     2".to_string(),
                "previous:       existed".to_string(),
            ]
        );

        let deleted = json!({ "key": "layout", "removed": true });
        assert_eq!(
            format_ui_storage_delete_result(deleted.as_object().unwrap()),
            vec![
                "key:            layout".to_string(),
                "removed:        yes".to_string(),
            ]
        );

        let cleared = json!({ "removedCount": 2, "removedKeys": ["a", "b"] });
        assert_eq!(
            format_ui_storage_clear_result(cleared.as_object().unwrap()),
            vec![
                "removed:        2 key(s)".to_string(),
                "  a".to_string(),
                "  b".to_string(),
            ]
        );
    }

    #[test]
    fn ui_storage_unavailable_is_an_execution_error_with_its_server_code() {
        let failure = Failure::from(TransportError::Failed(RemoteError {
            code: "ui_unavailable".to_string(),
            message: "No active UI window is available".to_string(),
            details: None,
        }));
        assert_eq!(failure.exit_code(), 5);
        assert_eq!(failure.code(), "ui_unavailable");
        let payload = failure_json(&failure);
        assert_eq!(payload["error"]["code"], "ui_unavailable");
    }
}
