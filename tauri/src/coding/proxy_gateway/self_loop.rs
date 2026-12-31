use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use serde_json::Value;
use crate::host::Manager;

use crate::db::SqliteDbState;

use super::listen::validate_listen_host;
use super::runtime::{codex_base_url_from_config, ProxyGatewayState};
use super::settings::load_settings_from_sqlite_state;
use super::types::{GatewayCliKey, ProxyGatewaySettings, ProxyGatewayStatus};

/// Whether `target` reaches a listener bound to `listener`.
///
/// IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) are canonicalized before
/// comparison so `::ffff:127.0.0.1` and `127.0.0.1` match each other. A
/// wildcard listener (`0.0.0.0` / `::`) also accepts connections addressed to
/// any local interface IP; binding an ephemeral UDP socket is a side-effect
/// free way to check address ownership without sending traffic.
fn is_listener_address(target: IpAddr, listener: IpAddr) -> bool {
    let target = target.to_canonical();
    let listener = listener.to_canonical();
    if target == listener {
        return true;
    }
    if listener.is_loopback() {
        return target.is_loopback() || target.is_unspecified();
    }
    if listener.is_unspecified() {
        return target.is_loopback()
            || target.is_unspecified()
            || UdpSocket::bind((target, 0)).is_ok();
    }
    false
}

fn url_matches_listener(url: &reqwest::Url, listen_addr: SocketAddr) -> bool {
    let Some(target_port) = url.port_or_known_default() else {
        return false;
    };
    if target_port != listen_addr.port() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let normalized = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let listener_ip = listen_addr.ip();
    if normalized == "localhost" || normalized.ends_with(".localhost") {
        let listener_ip = listener_ip.to_canonical();
        listener_ip.is_loopback() || listener_ip.is_unspecified()
    } else if let Ok(ip) = normalized.parse::<IpAddr>() {
        is_listener_address(ip, listener_ip)
    } else {
        false
    }
}

fn decode_percent_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[index + 1] as char).to_digit(16)?;
            let lo = (bytes[index + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn decode_plugin_provider_id_segment(raw_id: &str) -> Option<String> {
    let decoded = decode_percent_segment(raw_id)?.trim().to_string();
    if decoded.is_empty() || decoded == "." || decoded == ".." || decoded.contains(['/', '\\']) {
        return None;
    }
    Some(decoded)
}

/// Root compatibility paths served by the built-in model router when the
/// `rootCompatEnabled` switch is on: Anthropic root, OpenAI `/v1`, Gemini
/// `/v1beta`. Deeper paths and CLI takeover prefixes are never matched.
fn root_compat_model_router_provider_id(url: &reqwest::Url) -> Option<String> {
    let path = url.path();
    let normalized = if path == "/" {
        ""
    } else {
        path.trim_end_matches('/')
    };
    if matches!(normalized, "" | "/v1" | "/v1beta") {
        Some(crate::plugins::model_router::MODEL_ROUTER_PROVIDER_ID.to_string())
    } else {
        None
    }
}

/// Extract `<provider_id>` when `url` targets this gateway's own listener at
/// `/plugin/<provider_id>(/...)`. Returns `None` for any other host, port or
/// route so external URLs and true self-loop routes are never misclassified.
pub(crate) fn extract_plugin_provider_id_from_gateway_url(
    url: &reqwest::Url,
    listen_addr: SocketAddr,
) -> Option<String> {
    if !url_matches_listener(url, listen_addr) {
        return None;
    }
    let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
    if segments.next()? != "plugin" {
        return None;
    }
    decode_plugin_provider_id_segment(segments.next()?)
}

/// Root-compat aware variant of
/// [`extract_plugin_provider_id_from_gateway_url`]. With the switch enabled,
/// a local listener root path (`/`, `/v1`, `/v1beta`) resolves to the built-in
/// `model-router` provider so the gateway dispatches it in-process.
pub(crate) fn extract_plugin_provider_id_from_gateway_url_with_root_compat(
    url: &reqwest::Url,
    listen_addr: SocketAddr,
    root_compat_enabled: bool,
) -> Option<String> {
    if !url_matches_listener(url, listen_addr) {
        return None;
    }
    if let Some(provider_id) = extract_plugin_provider_id_from_gateway_url(url, listen_addr) {
        return Some(provider_id);
    }
    if root_compat_enabled {
        return root_compat_model_router_provider_id(url);
    }
    None
}

/// Extract `<provider_id>` when a configured `base_url` points to any of this
/// gateway's own listening addresses at `/plugin/<provider_id>(/...)`.
#[cfg(test)]
pub(crate) fn extract_local_gateway_plugin_provider_id(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
) -> Option<String> {
    extract_local_gateway_plugin_provider_id_with_root_compat(base_url, gateway_addrs, false)
}

/// Root-compat aware variant of
/// `extract_local_gateway_plugin_provider_id`.
pub(crate) fn extract_local_gateway_plugin_provider_id_with_root_compat(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> Option<String> {
    let trimmed = base_url.trim().trim_end_matches("##").trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    for &addr in gateway_addrs {
        if let Some(provider_id) = extract_plugin_provider_id_from_gateway_url_with_root_compat(
            &parsed,
            addr,
            root_compat_enabled,
        ) {
            return Some(provider_id);
        }
    }
    None
}

/// Whether `base_url` points at this gateway's own built-in model router
/// route. Remote `/plugin/<id>` URLs are never matched, even when they share
/// the gateway port.
#[cfg(test)]
pub(crate) fn is_local_gateway_model_router_url(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
) -> bool {
    is_local_gateway_model_router_url_with_root_compat(base_url, gateway_addrs, false)
}

/// Root-compat aware variant of `is_local_gateway_model_router_url`.
pub(crate) fn is_local_gateway_model_router_url_with_root_compat(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    extract_local_gateway_plugin_provider_id_with_root_compat(
        base_url,
        gateway_addrs,
        root_compat_enabled,
    )
    .is_some_and(|provider_id| {
        crate::plugins::model_router::is_model_router_provider(&provider_id, None)
    })
}

fn url_host_is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let normalized = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized == "localhost" || normalized.ends_with(".localhost") {
        return true;
    }
    let Ok(ip) = normalized.parse::<IpAddr>() else {
        return false;
    };
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

fn is_loopback_plugin_route_path(url: &reqwest::Url) -> bool {
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let mut segments = segments.filter(|segment| !segment.is_empty());
    if segments.next() != Some("plugin") {
        return false;
    }
    let Some(raw_id) = segments.next() else {
        return false;
    };
    decode_plugin_provider_id_segment(raw_id).is_some()
}

/// Conservative fallback used only when the gateway's listening addresses are
/// unknown: accept loopback-hosted `/plugin/<provider_id>(/...)` routes.
/// Remote IPs and domains are never matched.
#[cfg(test)]
pub(crate) fn is_loopback_plugin_route_url(base_url: &str) -> bool {
    is_loopback_plugin_route_url_with_root_compat(base_url, false)
}

/// Root-compat aware variant of `is_loopback_plugin_route_url`. With the
/// switch enabled, a loopback-hosted root path (`/`, `/v1`, `/v1beta`) also
/// resolves to the local model router.
pub(crate) fn is_loopback_plugin_route_url_with_root_compat(
    base_url: &str,
    root_compat_enabled: bool,
) -> bool {
    let trimmed = base_url.trim().trim_end_matches("##").trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !url_host_is_loopback(&parsed) {
        return false;
    }
    if is_loopback_plugin_route_path(&parsed) {
        return true;
    }
    root_compat_enabled && root_compat_model_router_provider_id(&parsed).is_some()
}

fn self_loopback_error(listen_addr: SocketAddr) -> String {
    format!(
        "Upstream URL targets the proxy gateway's own listening port ({}); refusing to forward to prevent a self-loop",
        listen_addr.port()
    )
}

/// Reject targeting this proxy gateway's own listening socket to prevent
/// infinite loopback recursion and OOM. The error message deliberately omits
/// the URL so query-string API keys never leak.
pub(crate) fn ensure_url_not_self_loopback(
    url: &reqwest::Url,
    listen_addr: SocketAddr,
) -> Result<(), String> {
    if url_matches_listener(url, listen_addr) {
        return Err(self_loopback_error(listen_addr));
    }
    Ok(())
}

/// Async variant for the forwarding path. Runs the synchronous checks first;
/// when the port matches and the host is a non-`localhost` domain name, DNS
/// aliases that resolve to a local listener address are rejected too. Port
/// mismatches never trigger a DNS lookup, and the error never includes the
/// URL (which may carry API keys in its path or query).
pub async fn ensure_url_not_self_loopback_async(
    url: &str,
    listen_addr: SocketAddr,
) -> Result<(), String> {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Ok(());
    };
    ensure_url_not_self_loopback(&parsed, listen_addr)?;
    if parsed.port_or_known_default() != Some(listen_addr.port()) {
        return Ok(());
    }
    let Some(raw_host) = parsed.host_str() else {
        return Ok(());
    };
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if host.is_empty() || host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost" || host_lower.ends_with(".localhost") {
        return Ok(());
    }
    let Ok(mut addresses) = tokio::net::lookup_host((host, listen_addr.port())).await else {
        return Ok(());
    };
    if addresses.any(|address| is_listener_address(address.ip(), listen_addr.ip())) {
        return Err(self_loopback_error(listen_addr));
    }
    Ok(())
}

fn parse_gateway_socket_addr(host: &str, port: u16) -> Option<SocketAddr> {
    if port == 0 {
        return None;
    }
    let normalized = validate_listen_host(host).unwrap_or_else(|_| host.trim().to_string());
    let ip = match normalized.to_ascii_lowercase().as_str() {
        "localhost" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        other => other
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .ok()?,
    };
    Some(SocketAddr::new(ip, port))
}

fn push_unique_addr(addrs: &mut Vec<SocketAddr>, addr: Option<SocketAddr>) {
    if let Some(addr) = addr {
        if !addrs.contains(&addr) {
            addrs.push(addr);
        }
    }
}

pub(crate) fn gateway_addrs_from_status_and_settings(
    status: Option<&ProxyGatewayStatus>,
    settings: Option<&ProxyGatewaySettings>,
) -> Vec<SocketAddr> {
    let mut addrs = Vec::new();
    if let Some(status) = status {
        if status.running {
            if let Some(port) = status.listen_port {
                push_unique_addr(&mut addrs, parse_gateway_socket_addr(&status.listen_host, port));
            }
        }
    }
    if let Some(settings) = settings {
        push_unique_addr(
            &mut addrs,
            parse_gateway_socket_addr(&settings.listen_host, settings.listen_port),
        );
    }
    addrs
}

pub(crate) fn gateway_addrs_with_active(
    listen_addr: Option<SocketAddr>,
    settings: Option<&ProxyGatewaySettings>,
) -> Vec<SocketAddr> {
    let mut addrs = Vec::new();
    push_unique_addr(&mut addrs, listen_addr);
    for addr in gateway_addrs_from_status_and_settings(None, settings) {
        push_unique_addr(&mut addrs, Some(addr));
    }
    addrs
}

pub(crate) fn configured_and_active_gateway_addrs<R: crate::host::Runtime>(
    db: &SqliteDbState,
    app: Option<&crate::host::AppHandle<R>>,
) -> Vec<SocketAddr> {
    let active_status = app
        .and_then(|handle| handle.try_state::<ProxyGatewayState>())
        .and_then(|state| state.manager.lock().ok().map(|manager| manager.status()));
    let configured = load_settings_from_sqlite_state(db).ok();
    gateway_addrs_from_status_and_settings(active_status.as_ref(), configured.as_ref())
}

pub(crate) fn ensure_base_url_not_gateway_self_loop(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> Result<(), String> {
    let trimmed = base_url.trim().trim_end_matches("##").trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return Ok(());
    };
    for &addr in gateway_addrs {
        // Pointing at `/plugin/<provider_id>` (or, with root compatibility on,
        // at the root `/`, `/v1` or `/v1beta` model-router paths) on this
        // gateway is recognized at runtime and dispatched in-process, so it is
        // safe to save and engage.
        if extract_plugin_provider_id_from_gateway_url_with_root_compat(
            &parsed,
            addr,
            root_compat_enabled,
        )
        .is_some()
        {
            continue;
        }
        ensure_url_not_self_loopback(&parsed, addr).map_err(|_| {
            format!(
                "Base URL 不能指向本机代理网关端口（{}），否则会导致回环死循环。如需接入插件渠道，请填写 /plugin/<渠道ID> 或使用「从插件导入」。",
                addr.port()
            )
        })?;
    }
    Ok(())
}

fn has_plugin_provider_meta(meta: Option<&Value>) -> bool {
    meta.and_then(|value| {
        value
            .get("pluginProvider")
            .or_else(|| value.get("plugin_provider"))
    })
    .is_some_and(|value| !value.is_null())
}

fn push_non_empty(urls: &mut Vec<String>, candidate: Option<&str>) {
    if let Some(value) = candidate.map(str::trim).filter(|value| !value.is_empty()) {
        urls.push(value.to_string());
    }
}

fn extract_grok_toml_base_urls(config_toml: &str, urls: &mut Vec<String>) {
    let Ok(parsed) = toml::from_str::<toml::Value>(config_toml) else {
        return;
    };
    push_non_empty(urls, parsed.get("base_url").and_then(toml::Value::as_str));
    if let Some(models) = parsed.get("models").and_then(toml::Value::as_array) {
        for model in models {
            push_non_empty(urls, model.get("base_url").and_then(toml::Value::as_str));
        }
    }
}

fn extract_cli_provider_base_urls(cli_key: GatewayCliKey, settings_config: &str) -> Vec<String> {
    let Ok(settings) = serde_json::from_str::<Value>(settings_config) else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    match cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => {
            push_non_empty(
                &mut urls,
                settings.pointer("/env/ANTHROPIC_BASE_URL").and_then(Value::as_str),
            );
        }
        GatewayCliKey::Codex => {
            if let Some(config_toml) = settings.get("config").and_then(Value::as_str) {
                if let Some(url) = codex_base_url_from_config(config_toml) {
                    push_non_empty(&mut urls, Some(&url));
                }
            }
        }
        GatewayCliKey::Grok => {
            if let Some(models) = settings
                .pointer("/modelCatalog/models")
                .and_then(Value::as_array)
            {
                for model in models {
                    push_non_empty(
                        &mut urls,
                        model
                            .get("baseUrl")
                            .or_else(|| model.get("base_url"))
                            .and_then(Value::as_str),
                    );
                }
            }
            if let Some(config_toml) = settings.get("config").and_then(Value::as_str) {
                extract_grok_toml_base_urls(config_toml, &mut urls);
            }
        }
        GatewayCliKey::Kimi => {
            if let Some(configs) = settings.get("providerConfigs").and_then(Value::as_object) {
                for config in configs.values() {
                    push_non_empty(
                        &mut urls,
                        config
                            .get("base_url")
                            .or_else(|| config.get("baseUrl"))
                            .and_then(Value::as_str),
                    );
                }
            }
        }
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
            push_non_empty(
                &mut urls,
                settings
                    .pointer("/env/GOOGLE_GEMINI_BASE_URL")
                    .and_then(Value::as_str),
            );
            push_non_empty(
                &mut urls,
                settings
                    .pointer("/env/GOOGLE_VERTEX_BASE_URL")
                    .and_then(Value::as_str),
            );
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy | GatewayCliKey::OpenCode => {}
    }
    urls
}

/// Configuration-layer guard for gateway-takeover CLI providers.
///
/// Official accounts and plugin-backed providers (`meta.pluginProvider`) are
/// exempt because they never forward HTTP requests to `settings_config`'s base
/// URL; custom providers targeting this gateway's own listening port are
/// rejected before persisting so self-loops fail at save time.
pub(crate) fn ensure_cli_provider_not_gateway_self_loop<R: crate::host::Runtime>(
    db: &SqliteDbState,
    app: Option<&crate::host::AppHandle<R>>,
    cli_key: GatewayCliKey,
    category: &str,
    settings_config: &str,
    meta: Option<&Value>,
) -> Result<(), String> {
    if category.eq_ignore_ascii_case("official") || has_plugin_provider_meta(meta) {
        return Ok(());
    }
    let gateway_addrs = configured_and_active_gateway_addrs(db, app);
    if gateway_addrs.is_empty() {
        return Ok(());
    }
    let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);
    for url in extract_cli_provider_base_urls(cli_key, settings_config) {
        ensure_base_url_not_gateway_self_loop(&url, &gateway_addrs, root_compat_enabled)?;
    }
    Ok(())
}

/// Takeover-layer guard ensuring a non-plugin candidate provider cannot route
/// back into the running or configured proxy gateway port.
#[cfg(test)]
pub(crate) fn ensure_takeover_provider_not_gateway_self_loop(
    base_url: &str,
    is_plugin_provider: bool,
    gateway_status: &ProxyGatewayStatus,
    settings: &ProxyGatewaySettings,
) -> Result<(), String> {
    ensure_takeover_provider_not_gateway_self_loop_with_root_compat(
        base_url,
        is_plugin_provider,
        gateway_status,
        settings,
        false,
    )
}

/// Root-compat aware variant of
/// `ensure_takeover_provider_not_gateway_self_loop`.
pub(crate) fn ensure_takeover_provider_not_gateway_self_loop_with_root_compat(
    base_url: &str,
    is_plugin_provider: bool,
    gateway_status: &ProxyGatewayStatus,
    settings: &ProxyGatewaySettings,
    root_compat_enabled: bool,
) -> Result<(), String> {
    if is_plugin_provider {
        return Ok(());
    }
    let gateway_addrs = gateway_addrs_from_status_and_settings(Some(gateway_status), Some(settings));
    ensure_base_url_not_gateway_self_loop(base_url, &gateway_addrs, root_compat_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::settings::save_settings_to_sqlite_state;
    use serde_json::json;

    fn gateway_settings_on(port: u16) -> ProxyGatewaySettings {
        ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: port,
            ..ProxyGatewaySettings::default()
        }
    }

    #[test]
    fn rejects_claude_provider_targeting_configured_gateway_port() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        save_settings_to_sqlite_state(&db, gateway_settings_on(37123)).unwrap();

        let err = ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &json!({ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic" } })
                .to_string(),
            None,
        )
        .unwrap_err();
        assert!(err.contains("37123"));
        assert!(!err.contains("/anthropic"));

        // Localhost alias and AxonHub `##` suffix are also rejected.
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &json!({ "env": { "ANTHROPIC_BASE_URL": "http://localhost:37123/v1/messages##" } })
                .to_string(),
            None,
        )
        .is_err());

        // Other local ports and external URLs remain allowed.
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &json!({ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:11434/v1" } }).to_string(),
            None,
        )
        .is_ok());
    }

    #[test]
    fn exempts_plugin_backed_and_official_providers() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        save_settings_to_sqlite_state(&db, gateway_settings_on(37123)).unwrap();
        let settings = json!({
            "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin/qoder/v1" }
        })
        .to_string();

        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &settings,
            Some(&json!({ "pluginProvider": { "providerId": "qoder" } })),
        )
        .is_ok());

        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "official",
            &settings,
            None,
        )
        .is_ok());
    }

    #[test]
    fn rejects_codex_grok_kimi_gemini_and_claude_desktop_self_loops() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        save_settings_to_sqlite_state(&db, gateway_settings_on(37123)).unwrap();

        let codex_settings = json!({
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"http://localhost:37123/openai/v1\"\n"
        })
        .to_string();
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Codex,
            "custom",
            &codex_settings,
            None,
        )
        .is_err());

        let grok_settings = json!({
            "modelCatalog": {
                "models": [{ "id": "grok-3", "baseUrl": "http://[::1]:37123/grok/v1" }]
            }
        })
        .to_string();
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Grok,
            "custom",
            &grok_settings,
            None,
        )
        .is_err());

        let kimi_settings = json!({
            "providerConfigs": {
                "managed:kimi-code": { "base_url": "http://127.0.0.1:37123/kimi/v1" }
            }
        })
        .to_string();
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Kimi,
            "custom",
            &kimi_settings,
            None,
        )
        .is_err());

        let gemini_settings = json!({
            "env": { "GOOGLE_GEMINI_BASE_URL": "http://127.0.0.1:37123/gemini/v1beta" }
        })
        .to_string();
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Gemini,
            "custom",
            &gemini_settings,
            None,
        )
        .is_err());

        let desktop_settings = json!({
            "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic" }
        })
        .to_string();
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::ClaudeDesktop,
            "custom",
            &desktop_settings,
            None,
        )
        .is_err());
    }

    #[test]
    fn takeover_guard_checks_active_auto_selected_port() {
        let settings = gateway_settings_on(37123);
        let status = ProxyGatewayStatus {
            running: true,
            listen_host: "127.0.0.1".to_string(),
            listen_port: Some(41234),
            base_url: Some("http://127.0.0.1:41234".to_string()),
            ..ProxyGatewayStatus::stopped(&settings, None)
        };

        assert!(ensure_takeover_provider_not_gateway_self_loop(
            "http://127.0.0.1:41234/openai/v1",
            false,
            &status,
            &settings,
        )
        .is_err());
        assert!(ensure_takeover_provider_not_gateway_self_loop(
            "http://127.0.0.1:41234/plugin/qoder/v1",
            true,
            &status,
            &settings,
        )
        .is_ok());
    }

    #[test]
    fn recognizes_and_allows_local_gateway_plugin_routes_without_allowing_other_self_loops() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = gateway_settings_on(37123);
        save_settings_to_sqlite_state(&db, settings.clone()).unwrap();
        let addrs = gateway_addrs_from_status_and_settings(None, Some(&settings));

        assert_eq!(
            extract_local_gateway_plugin_provider_id("http://127.0.0.1:37123/plugin/qoder", &addrs)
                .as_deref(),
            Some("qoder")
        );
        assert_eq!(
            extract_local_gateway_plugin_provider_id(
                "http://localhost:37123/plugin/qoder-cn/v1/messages##",
                &addrs
            )
            .as_deref(),
            Some("qoder-cn")
        );
        assert_eq!(
            extract_local_gateway_plugin_provider_id("http://127.0.0.1:37123/plugin", &addrs),
            None
        );
        assert_eq!(
            extract_local_gateway_plugin_provider_id("https://example.com/plugin/qoder", &addrs),
            None
        );

        // Custom providers pointing at `/plugin/<id>` on the local gateway pass
        // config-layer validation (runtime routes them in-process to the plugin host).
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &json!({ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin/qoder" } })
                .to_string(),
            None,
        )
        .is_ok());

        // Missing `<provider_id>` or non-plugin gateway routes are still rejected.
        assert!(ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
            &db,
            None,
            GatewayCliKey::Claude,
            "custom",
            &json!({ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin" } })
                .to_string(),
            None,
        )
        .is_err());
    }

    #[test]
    fn treats_unspecified_hosts_as_the_loopback_listener() {
        let listen_addr: SocketAddr = "127.0.0.1:37123".parse().unwrap();
        for url in [
            "http://0.0.0.0:37123/anthropic",
            "http://[::]:37123/anthropic",
            "http://[::ffff:0.0.0.0]:37123/anthropic",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            assert!(
                ensure_url_not_self_loopback(&parsed, listen_addr).is_err(),
                "{url} reaches the loopback listener and must be rejected"
            );
            assert!(extract_plugin_provider_id_from_gateway_url(&parsed, listen_addr).is_none());
        }

        // A `/plugin/<id>` route on the same unspecified hosts is still
        // recognized so it can be dispatched in-process to the Bun host.
        for url in [
            "http://0.0.0.0:37123/plugin/demo",
            "http://[::]:37123/plugin/demo",
            "http://[::ffff:0.0.0.0]:37123/plugin/demo",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            assert_eq!(
                extract_plugin_provider_id_from_gateway_url(&parsed, listen_addr).as_deref(),
                Some("demo"),
                "{url} must be recognized as a plugin route"
            );
        }
    }

    fn local_non_loopback_ipv4() -> Option<IpAddr> {
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("192.0.2.1:9").ok()?;
        let ip = socket.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
    }

    #[test]
    fn matches_ipv4_mapped_addresses_and_wildcard_listener_interface_ips() {
        let mapped_listener: SocketAddr = "[::ffff:127.0.0.1]:37123".parse().unwrap();
        for url in [
            "http://127.0.0.1:37123/v1?key=private-token",
            "http://[::ffff:127.0.0.1]:37123/v1",
            "http://localhost:37123/v1",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            let error = ensure_url_not_self_loopback(&parsed, mapped_listener)
                .expect_err("mapped loopback listener must reject local targets");
            assert!(!error.contains("private-token"), "{error}");
            assert!(!error.contains("key="), "{error}");
        }
        let parsed = reqwest::Url::parse("http://127.0.0.1:11434/v1").unwrap();
        assert!(ensure_url_not_self_loopback(&parsed, mapped_listener).is_ok());

        let concrete_listener: SocketAddr = "192.0.2.10:37123".parse().unwrap();
        let mapped_target = reqwest::Url::parse("http://[::ffff:192.0.2.10]:37123/v1").unwrap();
        assert!(ensure_url_not_self_loopback(&mapped_target, concrete_listener).is_err());

        let wildcard_listener: SocketAddr = "0.0.0.0:37123".parse().unwrap();
        for url in [
            "http://127.0.0.1:37123/v1",
            "http://[::ffff:127.0.0.1]:37123/v1",
            "http://0.0.0.0:37123/v1",
        ] {
            let parsed = reqwest::Url::parse(url).unwrap();
            assert!(
                ensure_url_not_self_loopback(&parsed, wildcard_listener).is_err(),
                "{url} must be rejected on a wildcard listener"
            );
        }
        let non_local = reqwest::Url::parse("http://192.0.2.10:37123/v1").unwrap();
        assert!(ensure_url_not_self_loopback(&non_local, wildcard_listener).is_ok());
        let other_port = reqwest::Url::parse("http://127.0.0.1:11434/v1").unwrap();
        assert!(ensure_url_not_self_loopback(&other_port, wildcard_listener).is_ok());

        if let Some(local_ip) = local_non_loopback_ipv4() {
            let local_url =
                reqwest::Url::parse(&format!("http://{local_ip}:37123/v1")).unwrap();
            assert!(
                ensure_url_not_self_loopback(&local_url, wildcard_listener).is_err(),
                "wildcard listener must reject local interface IP {local_ip}"
            );
        }
    }

    #[tokio::test]
    async fn async_guard_checks_dns_aliases_only_for_matching_ports() {
        let listen_addr: SocketAddr = "127.0.0.1:37123".parse().unwrap();

        // Non-matching ports are allowed and must not perform DNS lookups.
        assert!(
            ensure_url_not_self_loopback_async(
                "http://does-not-exist.invalid:11434/v1?key=private-token",
                listen_addr,
            )
            .await
            .is_ok()
        );

        // Sync-covered aliases and IP literals are rejected without DNS.
        for url in [
            "http://127.0.0.1:37123/v1",
            "http://localhost:37123/v1",
            "http://proxy.localhost:37123/v1",
            "http://[::ffff:127.0.0.1]:37123/v1",
        ] {
            assert!(
                ensure_url_not_self_loopback_async(url, listen_addr).await.is_err(),
                "{url}"
            );
        }

        let mut exercised_dns_alias = false;
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(hostname) = std::env::var("COMPUTERNAME") {
            candidates.push(hostname);
        }
        if let Ok(hostname) = std::env::var("HOSTNAME") {
            candidates.push(hostname);
        }
        candidates.push("localhost.localdomain".to_string());
        candidates.push("ip6-localhost".to_string());
        for candidate in candidates {
            let candidate = candidate.trim().to_string();
            if candidate.is_empty() || candidate.eq_ignore_ascii_case("localhost") {
                continue;
            }
            let Ok(resolved) = tokio::net::lookup_host((candidate.as_str(), 37123)).await else {
                continue;
            };
            let Some(address) = resolved.into_iter().next() else {
                continue;
            };
            let listener = SocketAddr::new(address.ip(), 37123);
            let url = format!("http://{candidate}:37123/v1?key=private-token");
            let error = ensure_url_not_self_loopback_async(&url, listener)
                .await
                .expect_err("DNS alias resolving to the listener must be rejected");
            assert!(!error.contains("private-token"));
            assert!(!error.contains(&candidate));
            exercised_dns_alias = true;
            break;
        }
        assert!(
            exercised_dns_alias,
            "expected at least one localhost hostname alias to resolve for the DNS check"
        );
    }

    #[test]
    fn local_model_router_url_checks_host_and_port() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];

        assert!(is_local_gateway_model_router_url(
            "http://127.0.0.1:37123/plugin/model-router",
            &addrs
        ));
        assert!(is_local_gateway_model_router_url(
            "http://127.0.0.1:37123/plugin/model-router/v1##",
            &addrs
        ));
        assert!(!is_local_gateway_model_router_url(
            "http://127.0.0.1:37123/plugin/demo/v1",
            &addrs
        ));
        // A remote host on the same port is never this gateway.
        assert!(!is_local_gateway_model_router_url(
            "http://192.0.2.10:37123/plugin/model-router",
            &addrs
        ));
        // Same host on a different port is not this gateway either.
        assert!(!is_local_gateway_model_router_url(
            "http://127.0.0.1:47123/plugin/model-router",
            &addrs
        ));
    }

    #[test]
    fn loopback_plugin_route_fallback_only_matches_loopback_hosts() {
        for url in [
            "http://127.0.0.1:47123/plugin/model-router",
            "http://localhost:37123/plugin/demo/v1",
            "http://[::1]:37123/plugin/demo",
            "http://[::ffff:127.0.0.1]:37123/plugin/demo##",
            "http://0.0.0.0:37123/plugin/demo",
        ] {
            assert!(is_loopback_plugin_route_url(url), "{url}");
        }
        for url in [
            "http://192.0.2.10:37123/plugin/model-router",
            "https://example.com/plugin/model-router",
            "http://127.0.0.1:37123/not-plugin/x",
            "http://127.0.0.1:37123/plugin",
            "http://127.0.0.1:37123/plugin/..",
        ] {
            assert!(!is_loopback_plugin_route_url(url), "{url}");
        }
    }

    #[test]
    fn gateway_addrs_with_active_puts_listen_addr_first_and_dedupes() {
        let settings = gateway_settings_on(37123);
        let active: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        assert_eq!(
            gateway_addrs_with_active(Some(active), Some(&settings)),
            vec![active, "127.0.0.1:37123".parse().unwrap()]
        );

        let same: SocketAddr = "127.0.0.1:37123".parse().unwrap();
        assert_eq!(
            gateway_addrs_with_active(Some(same), Some(&settings)),
            vec![same]
        );
        assert_eq!(
            gateway_addrs_with_active(None, Some(&settings)),
            vec![same]
        );
        assert!(gateway_addrs_with_active(None, None).is_empty());
    }

    #[test]
    fn root_compat_extracts_model_router_only_for_local_short_root_paths() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];

        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/",
            "http://localhost:37123/v1",
            "http://127.0.0.1:37123/v1/",
            "http://[::1]:37123/v1beta",
            "http://127.0.0.1:37123/v1beta##",
        ] {
            assert_eq!(
                extract_local_gateway_plugin_provider_id(url, &addrs),
                None,
                "{url}: disabled switch must keep rejecting root paths"
            );
            assert_eq!(
                extract_local_gateway_plugin_provider_id_with_root_compat(url, &addrs, true)
                    .as_deref(),
                Some("model-router"),
                "{url}"
            );
            assert!(is_local_gateway_model_router_url_with_root_compat(
                url, &addrs, true
            ));
            assert!(!is_local_gateway_model_router_url_with_root_compat(
                url, &addrs, false
            ));
            assert!(ensure_base_url_not_gateway_self_loop(url, &addrs, false).is_err(), "{url}");
            assert!(ensure_base_url_not_gateway_self_loop(url, &addrs, true).is_ok(), "{url}");
        }

        for rejected in [
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/grok/v1",
            "http://127.0.0.1:37123/kimi/v1",
            "http://127.0.0.1:37123/gemini/v1beta",
            "http://127.0.0.1:37123/agent/demo",
            "http://127.0.0.1:37123/mcp",
            "http://127.0.0.1:37123/v1/chat/completions",
            "http://127.0.0.1:37123/v1beta/models",
        ] {
            assert_eq!(
                extract_local_gateway_plugin_provider_id_with_root_compat(rejected, &addrs, true),
                None,
                "{rejected}"
            );
            assert!(ensure_base_url_not_gateway_self_loop(rejected, &addrs, true).is_err(), "{rejected}");
        }

        for remote in [
            "http://192.0.2.10:37123/v1",
            "http://192.0.2.10:37123",
            "http://127.0.0.1:47123/v1",
        ] {
            assert_eq!(
                extract_local_gateway_plugin_provider_id_with_root_compat(remote, &addrs, true),
                None,
                "{remote}"
            );
            assert!(ensure_base_url_not_gateway_self_loop(remote, &addrs, true).is_ok(), "{remote}");
        }
    }

    #[test]
    fn root_compat_loopback_fallback_only_accepts_loopback_short_root_paths() {
        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/",
            "http://localhost:47123/v1",
            "http://[::1]:37123/v1beta",
            "http://0.0.0.0:37123/v1##",
        ] {
            assert!(!is_loopback_plugin_route_url(url), "{url}");
            assert!(is_loopback_plugin_route_url_with_root_compat(url, true), "{url}");
            assert!(!is_loopback_plugin_route_url_with_root_compat(url, false), "{url}");
        }
        for url in [
            "http://127.0.0.1:37123/v1/chat/completions",
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/mcp",
            "https://example.com/v1",
            "http://192.0.2.10:37123/v1",
        ] {
            assert!(!is_loopback_plugin_route_url_with_root_compat(url, true), "{url}");
        }
    }

    #[test]
    fn cli_self_loop_guard_honors_the_stored_root_compat_switch() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        save_settings_to_sqlite_state(&db, gateway_settings_on(37123)).unwrap();
        let check_claude = |db: &SqliteDbState, url: &str| {
            ensure_cli_provider_not_gateway_self_loop::<crate::host::DefaultRuntime>(
                db,
                None,
                GatewayCliKey::Claude,
                "custom",
                &json!({ "env": { "ANTHROPIC_BASE_URL": url } }).to_string(),
                None,
            )
        };

        assert!(check_claude(&db, "http://127.0.0.1:37123").is_err());
        assert!(check_claude(&db, "http://127.0.0.1:37123/v1beta").is_err());

        crate::plugins::store::set_model_router_settings_with_root_compat(
            &db,
            "adaptive",
            "disabled",
            1800,
            Some(true),
        )
        .unwrap();

        assert!(check_claude(&db, "http://127.0.0.1:37123").is_ok());
        assert!(check_claude(&db, "http://127.0.0.1:37123/v1").is_ok());
        assert!(check_claude(&db, "http://127.0.0.1:37123/v1beta").is_ok());
        assert!(check_claude(&db, "http://127.0.0.1:37123/anthropic").is_err());
        assert!(check_claude(&db, "http://127.0.0.1:37123/openai/v1").is_err());
        assert!(check_claude(&db, "http://127.0.0.1:37123/mcp").is_err());
    }
}
