//! Environment-driven configuration for the headless server binary.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use ai_toolbox_lib::control_api::settings::ControlApiApprovalMode;
use ai_toolbox_lib::plugins::types::{normalize_http_origin, origin_from_url};

pub const ENV_DATA_DIR: &str = "AI_TOOLBOX_DATA_DIR";
pub const ENV_HOST: &str = "AI_TOOLBOX_HOST";
pub const ENV_GATEWAY_PORT: &str = "AI_TOOLBOX_GATEWAY_PORT";
pub const ENV_PANEL_PORT: &str = "AI_TOOLBOX_PANEL_PORT";
pub const ENV_PLUGIN_PORT: &str = "AI_TOOLBOX_PLUGIN_PORT";
pub const ENV_PLUGIN_ORIGIN: &str = "AI_TOOLBOX_PLUGIN_ORIGIN";
pub const ENV_UI_DIR: &str = "AI_TOOLBOX_UI_DIR";
pub const ENV_PUBLIC_URL: &str = "AI_TOOLBOX_PUBLIC_URL";
pub const ENV_IS_DOCKER: &str = "AI_TOOLBOX_IS_DOCKER";
pub const ENV_ADMIN_USER: &str = "AI_TOOLBOX_ADMIN_USER";
pub const ENV_ADMIN_PASSWORD: &str = "AI_TOOLBOX_ADMIN_PASSWORD";
pub const ENV_ADMIN_PASSWORD_HASH: &str = "AI_TOOLBOX_ADMIN_PASSWORD_HASH";
pub const ENV_ALLOW_NO_KEY: &str = "AI_TOOLBOX_ALLOW_NO_KEY";
pub const ENV_TRUSTED_PROXIES: &str = "AI_TOOLBOX_TRUSTED_PROXIES";
pub const ENV_CONTROL_API_MODE: &str = "AI_TOOLBOX_CONTROL_API_MODE";
pub const ENV_IP_WHITELIST_DISABLE: &str = "AI_TOOLBOX_IP_WHITELIST_DISABLE";
pub const ENV_PANEL_ENTRY_DISABLE: &str = "AI_TOOLBOX_PANEL_ENTRY_DISABLE";
pub const ENV_IP_BAN_DISABLE: &str = "AI_TOOLBOX_IP_BAN_DISABLE";
/// Dynamic gateway request body limit override, read by the proxy gateway
/// runtime (`ai_toolbox_lib::coding::proxy_gateway::MAX_REQUEST_BODY_MB_ENV`).
pub const ENV_MAX_REQUEST_BODY_MB: &str = "AI_TOOLBOX_MAX_REQUEST_BODY_MB";

pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const DEFAULT_GATEWAY_PORT: u16 = 37123;

/// Control API approval policy configured for this server process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlApiMode {
    ReadOnly,
    WebApprove,
    AutoApprove,
}

impl ControlApiMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let trimmed = raw.map(str::trim).unwrap_or("");
        if trimmed.is_empty() {
            return Ok(Self::ReadOnly);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "read_only" | "readonly" => Ok(Self::ReadOnly),
            "web_approve" | "web-approve" => Ok(Self::WebApprove),
            "auto_approve" | "auto-approve" => Ok(Self::AutoApprove),
            other => Err(format!(
                "Invalid {ENV_CONTROL_API_MODE} value '{other}': expected read_only, web_approve or auto_approve"
            )),
        }
    }

    pub fn approval_mode(self) -> ControlApiApprovalMode {
        match self {
            Self::ReadOnly => ControlApiApprovalMode::ReadOnly,
            // Web approval means every action that needs approval is surfaced
            // to the panel for an explicit decision.
            Self::WebApprove => ControlApiApprovalMode::AlwaysAsk,
            Self::AutoApprove => ControlApiApprovalMode::AutoApprove,
        }
    }
}

/// Env-provided first-run admin seed. Only applied while the database has no
/// `panel_admin` record; after that the database is the only source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdminSeed {
    pub username: Option<String>,
    pub password: Option<String>,
    pub password_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub host: IpAddr,
    pub gateway_port: u16,
    /// Optional split-port panel listener. `None` means single-port mode where
    /// the panel and reverse-proxied gateway share `gateway_port`.
    pub panel_port: Option<u16>,
    /// Optional dedicated plugin-page listener port. When set, the panel
    /// router no longer serves `/_plugin/*`; this listener serves only plugin
    /// pages and their local services.
    pub plugin_port: Option<u16>,
    /// Optional externally visible origin for plugin pages (for example
    /// behind a reverse proxy).
    pub plugin_origin: Option<String>,
    pub ui_dir: PathBuf,
    pub public_url: Option<String>,
    pub is_docker: bool,
    pub admin_seed: AdminSeed,
    pub allow_no_key: bool,
    pub trusted_proxies_raw: String,
    pub control_api_mode: ControlApiMode,
    /// Emergency switch: disables the global IP allowlist (both panel and
    /// gateway scope) without touching the persisted configuration.
    pub ip_whitelist_disabled_by_env: bool,
    /// Emergency switch: disables the dedicated panel entry path without
    /// touching the persisted configuration.
    pub panel_entry_disabled_by_env: bool,
    /// Emergency switch: disables IP ban blocking (panel and gateway) without
    /// clearing persisted bans.
    pub ip_ban_disabled_by_env: bool,
}

impl ServerConfig {
    pub fn from_env(resolved_data_dir: PathBuf) -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok(), resolved_data_dir)
    }

    /// Pure parser with an injectable environment lookup for tests.
    pub fn from_lookup<F>(lookup: F, resolved_data_dir: PathBuf) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let data_dir = lookup(ENV_DATA_DIR)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|raw| normalize_path(&raw))
            .unwrap_or(resolved_data_dir);

        let host = parse_host(lookup(ENV_HOST).as_deref())?;
        let gateway_port = parse_port(
            ENV_GATEWAY_PORT,
            lookup(ENV_GATEWAY_PORT).as_deref(),
            DEFAULT_GATEWAY_PORT,
        )?;
        let panel_port = parse_optional_port(
            ENV_PANEL_PORT,
            lookup(ENV_PANEL_PORT).as_deref(),
        )?;
        if panel_port == Some(gateway_port) {
            return Err(format!(
                "{ENV_PANEL_PORT} ({gateway_port}) must differ from {ENV_GATEWAY_PORT}; omit it to use single-port mode"
            ));
        }
        let plugin_port = parse_optional_port(
            ENV_PLUGIN_PORT,
            lookup(ENV_PLUGIN_PORT).as_deref(),
        )?;
        if let Some(plugin_port) = plugin_port {
            if plugin_port == gateway_port || panel_port == Some(plugin_port) {
                return Err(format!(
                    "{ENV_PLUGIN_PORT} ({plugin_port}) must differ from {ENV_GATEWAY_PORT} and {ENV_PANEL_PORT}"
                ));
            }
        }
        let plugin_origin = match non_empty(lookup(ENV_PLUGIN_ORIGIN)) {
            None => None,
            Some(raw) => match normalize_http_origin(&raw) {
                Some(origin) => Some(origin),
                None => {
                    return Err(format!(
                        "Invalid {ENV_PLUGIN_ORIGIN} value '{raw}': expected an http(s) origin without path, query or credentials"
                    ));
                }
            },
        };

        let ui_dir = lookup(ENV_UI_DIR)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|raw| normalize_path(&raw))
            .unwrap_or_else(default_ui_dir);

        let public_url = lookup(ENV_PUBLIC_URL)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if let (Some(plugin_origin), Some(public_url)) = (plugin_origin.as_deref(), public_url.as_deref()) {
            if origin_from_url(public_url).as_deref() == Some(plugin_origin) {
                return Err(format!(
                    "{ENV_PLUGIN_ORIGIN} must differ from the origin of {ENV_PUBLIC_URL}"
                ));
            }
        }

        let is_docker = parse_bool_flag(lookup(ENV_IS_DOCKER).as_deref())
            .unwrap_or_else(|| Path::new("/.dockerenv").exists());

        let admin_seed = AdminSeed {
            username: non_empty(lookup(ENV_ADMIN_USER)),
            password: non_empty(lookup(ENV_ADMIN_PASSWORD)),
            password_hash: non_empty(lookup(ENV_ADMIN_PASSWORD_HASH)),
        };

        let allow_no_key = parse_bool_flag(lookup(ENV_ALLOW_NO_KEY).as_deref()).unwrap_or(false);
        let trusted_proxies_raw = lookup(ENV_TRUSTED_PROXIES)
            .map(|value| value.trim().to_string())
            .unwrap_or_default();
        let control_api_mode = ControlApiMode::parse(lookup(ENV_CONTROL_API_MODE).as_deref())?;
        let ip_whitelist_disabled_by_env =
            parse_bool_flag(lookup(ENV_IP_WHITELIST_DISABLE).as_deref()).unwrap_or(false);
        let panel_entry_disabled_by_env =
            parse_bool_flag(lookup(ENV_PANEL_ENTRY_DISABLE).as_deref()).unwrap_or(false);
        let ip_ban_disabled_by_env =
            parse_bool_flag(lookup(ENV_IP_BAN_DISABLE).as_deref()).unwrap_or(false);

        Ok(Self {
            data_dir,
            host,
            gateway_port,
            panel_port,
            plugin_port,
            plugin_origin,
            ui_dir,
            public_url,
            is_docker,
            admin_seed,
            allow_no_key,
            trusted_proxies_raw,
            control_api_mode,
            ip_whitelist_disabled_by_env,
            panel_entry_disabled_by_env,
            ip_ban_disabled_by_env,
        })
    }

    pub fn single_port(&self) -> bool {
        self.panel_port.is_none()
    }

    pub fn effective_panel_port(&self) -> u16 {
        self.panel_port.unwrap_or(self.gateway_port)
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn normalize_path(raw: &str) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn default_ui_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ui")
}

fn parse_host(raw: Option<&str>) -> Result<IpAddr, String> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    let value = if trimmed.is_empty() {
        DEFAULT_HOST
    } else if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    } else {
        trimmed
    };
    value.parse::<IpAddr>().map_err(|_| {
        format!("Invalid {ENV_HOST} value '{value}': expected an IP address such as 0.0.0.0 or 127.0.0.1")
    })
}

fn parse_port(name: &str, raw: Option<&str>, default: u16) -> Result<u16, String> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(default);
    };
    let port = value
        .parse::<u16>()
        .map_err(|_| format!("Invalid {name} value '{value}': expected a port number"))?;
    if port == 0 {
        return Err(format!("Invalid {name} value '0': port must be between 1 and 65535"));
    }
    Ok(port)
}

fn parse_optional_port(name: &str, raw: Option<&str>) -> Result<Option<u16>, String> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    parse_port(name, Some(value), 0).map(Some)
}

fn parse_bool_flag(raw: Option<&str>) -> Option<bool> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
