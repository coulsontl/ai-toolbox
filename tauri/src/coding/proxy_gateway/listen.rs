use super::types::{
    ProxyGatewayPortCheckInput, ProxyGatewayPortCheckResult, ProxyGatewaySettings,
    MAX_CLAUDE_SAFEGUARDS_TIMEOUT_SECS, MAX_SESSION_USAGE_SYNC_INTERVAL_SECS,
    MIN_CLAUDE_SAFEGUARDS_TIMEOUT_SECS, MIN_SESSION_USAGE_SYNC_INTERVAL_SECS,
};
use std::net::TcpListener;

const MIN_USER_PORT: u16 = 1024;
const AUTO_SELECT_SCAN_LIMIT: u16 = 100;

#[derive(Debug)]
pub struct BoundGatewayListener {
    pub listener: TcpListener,
    pub listen_host: String,
    pub listen_port: u16,
    pub base_url: String,
}

pub fn validate_listen_host(input: &str) -> Result<String, String> {
    let host = input.trim();
    if host.is_empty() {
        return Err("Gateway listen host cannot be empty".to_string());
    }
    if host.contains("://")
        || host.contains('/')
        || host.contains('\\')
        || host.chars().any(char::is_whitespace)
    {
        return Err("Gateway listen host must be a host only, not a URL or path".to_string());
    }

    match host {
        "127.0.0.1" | "localhost" => Ok("127.0.0.1".to_string()),
        // The wildcard host is only accepted together with plugin API key
        // authentication; the command layer enforces that pairing and the
        // runtime re-checks it before binding.
        "0.0.0.0" => Ok("0.0.0.0".to_string()),
        _ => Err(
            "Gateway only supports local loopback host 127.0.0.1 or wildcard host 0.0.0.0"
                .to_string(),
        ),
    }
}

/// The host a local client should connect to for a listener bound to `host`.
///
/// A wildcard listener (`0.0.0.0`, `::`, `[::]`) is reachable on this machine
/// as `127.0.0.1`; local CLI configs and health probes must never carry the
/// wildcard address itself.
pub fn local_connect_host(host: &str) -> &str {
    match host.trim() {
        "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        other => other,
    }
}

pub fn validate_listen_port(port: u16) -> Result<u16, String> {
    if port < MIN_USER_PORT {
        return Err("Gateway listen port must be 1024 or higher".to_string());
    }
    Ok(port)
}

pub fn validate_settings(settings: &ProxyGatewaySettings) -> Result<(String, u16), String> {
    let host = validate_listen_host(&settings.listen_host)?;
    let port = validate_listen_port(settings.listen_port)?;
    if settings.per_provider_retry_count > settings.max_retry_count {
        return Err("Gateway per-provider retry count cannot exceed max retry count".to_string());
    }
    if settings.rate_limit_retry_budget_secs > 3600 {
        return Err(format!(
            "Gateway rate-limit retry budget must be 0-3600 seconds, got {}",
            settings.rate_limit_retry_budget_secs
        ));
    }
    if !(MIN_SESSION_USAGE_SYNC_INTERVAL_SECS..=MAX_SESSION_USAGE_SYNC_INTERVAL_SECS)
        .contains(&settings.session_usage_sync_interval_secs)
    {
        return Err(format!(
            "Gateway session usage sync interval must be {MIN_SESSION_USAGE_SYNC_INTERVAL_SECS}-{MAX_SESSION_USAGE_SYNC_INTERVAL_SECS} seconds, got {}",
            settings.session_usage_sync_interval_secs
        ));
    }
    let classifier_model = settings.claude_safeguards_classifier_model.trim();
    let classifier_model_chars = classifier_model.chars().count();
    if classifier_model_chars > 256 {
        return Err(format!(
            "Claude safeguards classifier model must be at most 256 characters, got {classifier_model_chars}"
        ));
    }
    if classifier_model.chars().any(char::is_control) {
        return Err(
            "Claude safeguards classifier model cannot contain control characters".to_string(),
        );
    }
    if !(MIN_CLAUDE_SAFEGUARDS_TIMEOUT_SECS..=MAX_CLAUDE_SAFEGUARDS_TIMEOUT_SECS)
        .contains(&settings.claude_safeguards_timeout_secs)
    {
        return Err(format!(
            "Claude safeguards timeout must be {MIN_CLAUDE_SAFEGUARDS_TIMEOUT_SECS}-{MAX_CLAUDE_SAFEGUARDS_TIMEOUT_SECS} seconds, got {}",
            settings.claude_safeguards_timeout_secs
        ));
    }
    // Streaming/non-streaming timeouts must be positive so the runtime never
    // builds a zero Duration from persisted settings. The runtime also clamps
    // via `.max(1)`, but rejecting at save time gives users a clear error
    // instead of silently degrading to a 1s per-chunk idle.
    for (label, secs) in [
        (
            "streaming first byte timeout",
            settings.streaming_first_byte_timeout_secs,
        ),
        (
            "streaming idle timeout",
            settings.streaming_idle_timeout_secs,
        ),
        ("non-streaming timeout", settings.non_streaming_timeout_secs),
    ] {
        if secs == 0 {
            return Err(format!("Gateway {label} must be at least 1 second, got 0"));
        }
    }
    // Validate expression early so bad UI input fails at save time.
    super::retryable_status::parse_retryable_status_codes(&settings.retryable_status_codes)?;
    for (cli_key, app_config) in &settings.app_configs {
        for (label, secs) in [
            (
                "streaming first byte timeout",
                app_config.streaming_first_byte_timeout_secs,
            ),
            (
                "streaming idle timeout",
                app_config.streaming_idle_timeout_secs,
            ),
            (
                "non-streaming timeout",
                app_config.non_streaming_timeout_secs,
            ),
        ] {
            if matches!(secs, Some(0)) {
                return Err(format!(
                    "Gateway {} per-app {label} must be at least 1 second, got 0",
                    cli_key.as_str()
                ));
            }
        }
        if let (Some(per_provider), Some(max_retry)) = (
            app_config.per_provider_retry_count,
            app_config.max_retry_count,
        ) {
            if per_provider > max_retry {
                return Err(format!(
                    "Gateway {} per-app per-provider retry count cannot exceed max retry count",
                    cli_key.as_str()
                ));
            }
        }
    }
    Ok((host, port))
}

pub fn format_listen_base_url(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    if trimmed.contains(':') && !trimmed.starts_with('[') && !trimmed.ends_with(']') {
        format!("http://[{trimmed}]:{port}")
    } else {
        format!("http://{trimmed}:{port}")
    }
}

pub fn bind_gateway_listener(
    settings: &ProxyGatewaySettings,
) -> Result<BoundGatewayListener, String> {
    let (host, start_port) = validate_settings(settings)?;
    let max_port = if settings.port_auto_select {
        start_port.saturating_add(AUTO_SELECT_SCAN_LIMIT)
    } else {
        start_port
    };

    let mut last_error = None;
    for port in start_port..=max_port {
        match TcpListener::bind((host.as_str(), port)) {
            Ok(listener) => {
                listener.set_nonblocking(true).map_err(|error| {
                    format!("Failed to set gateway listener nonblocking: {error}")
                })?;
                let local_port = listener
                    .local_addr()
                    .map_err(|error| format!("Failed to read gateway listener address: {error}"))?
                    .port();
                return Ok(BoundGatewayListener {
                    listener,
                    listen_host: host.clone(),
                    listen_port: local_port,
                    // Local clients always connect to loopback even when the
                    // listener is bound to the wildcard address.
                    base_url: format_listen_base_url(local_connect_host(&host), local_port),
                });
            }
            Err(error) => {
                last_error = Some(error.to_string());
                if !settings.port_auto_select {
                    break;
                }
            }
        }
    }

    Err(format!(
        "Failed to bind gateway listener on {}:{}{}",
        host,
        start_port,
        last_error
            .map(|error| format!(" ({error})"))
            .unwrap_or_default()
    ))
}

/// Bind the gateway listener for the headless server listen override.
///
/// Unlike user-configured settings, the server may bind port `0` to select an
/// ephemeral loopback port (single-port mode) and may bind any valid IP host
/// supplied through `AI_TOOLBOX_HOST` (split-port mode). The persisted gateway
/// settings are never modified by this path.
pub fn bind_gateway_listener_for_server(
    host: &str,
    port: u16,
) -> Result<BoundGatewayListener, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("Gateway listen host cannot be empty".to_string());
    }
    let bind_host = if trimmed.eq_ignore_ascii_case("localhost") {
        "127.0.0.1".to_string()
    } else {
        trimmed
            .parse::<std::net::IpAddr>()
            .map_err(|_| format!("Gateway listen host must be an IP address, got '{trimmed}'"))?
            .to_string()
    };
    let listener = TcpListener::bind((bind_host.as_str(), port)).map_err(|error| {
        format!("Failed to bind gateway listener on {bind_host}:{port} ({error})")
    })?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("Failed to set gateway listener nonblocking: {error}"))?;
    let local_port = listener
        .local_addr()
        .map_err(|error| format!("Failed to read gateway listener address: {error}"))?
        .port();
    Ok(BoundGatewayListener {
        listener,
        listen_host: bind_host.clone(),
        listen_port: local_port,
        base_url: format_listen_base_url(local_connect_host(&bind_host), local_port),
    })
}

pub fn check_port_available(
    input: ProxyGatewayPortCheckInput,
) -> Result<ProxyGatewayPortCheckResult, String> {
    let host = validate_listen_host(&input.listen_host)?;
    let port = validate_listen_port(input.listen_port)?;
    let available = TcpListener::bind((host.as_str(), port)).is_ok();
    Ok(ProxyGatewayPortCheckResult {
        available,
        listen_host: host,
        listen_port: port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reserve_port() -> TcpListener {
        TcpListener::bind(("127.0.0.1", 0)).expect("reserve port")
    }

    #[test]
    fn localhost_is_normalized_to_loopback() {
        assert_eq!(validate_listen_host("localhost").unwrap(), "127.0.0.1");
    }

    #[test]
    fn loopback_host_is_accepted() {
        assert_eq!(validate_listen_host("127.0.0.1").unwrap(), "127.0.0.1");
    }

    #[test]
    fn listen_host_rejects_url() {
        assert!(validate_listen_host("http://127.0.0.1").is_err());
    }

    #[test]
    fn listen_host_rejects_path() {
        assert!(validate_listen_host("127.0.0.1/gateway").is_err());
    }

    #[test]
    fn wildcard_host_is_accepted_and_other_hosts_are_rejected() {
        assert_eq!(validate_listen_host("0.0.0.0").unwrap(), "0.0.0.0");
        for host in ["192.168.31.3", "example.com", "::", "[::]"] {
            assert!(validate_listen_host(host).is_err(), "{host}");
        }
    }

    #[test]
    fn local_connect_host_maps_wildcards_to_loopback() {
        for host in ["0.0.0.0", "::", "[::]", " 0.0.0.0 "] {
            assert_eq!(local_connect_host(host), "127.0.0.1", "{host}");
        }
        assert_eq!(local_connect_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(local_connect_host("localhost"), "localhost");
    }

    #[test]
    fn wildcard_host_binds_and_reports_a_loopback_base_url() {
        let reserved = reserve_port();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);

        let settings = ProxyGatewaySettings {
            listen_host: "0.0.0.0".to_string(),
            listen_port: port,
            port_auto_select: true,
            ..ProxyGatewaySettings::default()
        };
        let bound = bind_gateway_listener(&settings).unwrap();
        assert_eq!(bound.listen_host, "0.0.0.0");
        assert_eq!(
            bound.base_url,
            format!("http://127.0.0.1:{}", bound.listen_port),
            "local clients must never be pointed at the wildcard address"
        );
    }

    #[test]
    fn listen_port_rejects_privileged_port() {
        assert!(validate_listen_port(80).is_err());
    }

    #[test]
    fn check_port_available_reports_occupied_port() {
        let listener = reserve_port();
        let port = listener.local_addr().unwrap().port();
        let result = check_port_available(ProxyGatewayPortCheckInput {
            listen_host: "127.0.0.1".to_string(),
            listen_port: port,
        })
        .unwrap();
        assert!(!result.available);
    }

    #[test]
    fn auto_select_skips_occupied_port() {
        let listener = reserve_port();
        let occupied_port = listener.local_addr().unwrap().port();
        let settings = ProxyGatewaySettings {
            listen_port: occupied_port,
            port_auto_select: true,
            ..ProxyGatewaySettings::default()
        };

        let bound = bind_gateway_listener(&settings).unwrap();

        assert_ne!(bound.listen_port, occupied_port);
        assert_eq!(bound.listen_host, "127.0.0.1");
    }

    #[test]
    fn rate_limit_retry_budget_rejects_values_above_the_cap() {
        let mut settings = ProxyGatewaySettings {
            rate_limit_retry_budget_secs: 3600,
            ..ProxyGatewaySettings::default()
        };
        assert!(validate_settings(&settings).is_ok());

        settings.rate_limit_retry_budget_secs = 0;
        assert!(validate_settings(&settings).is_ok());

        settings.rate_limit_retry_budget_secs = 3601;
        let error = validate_settings(&settings).unwrap_err();
        assert!(error.contains("0-3600"), "{error}");
    }

    #[test]
    fn session_usage_sync_interval_rejects_values_outside_five_to_3600() {
        let mut settings = ProxyGatewaySettings {
            session_usage_sync_interval_secs: 5,
            ..ProxyGatewaySettings::default()
        };
        assert!(validate_settings(&settings).is_ok());

        settings.session_usage_sync_interval_secs = 3600;
        assert!(validate_settings(&settings).is_ok());

        for illegal in [0, 4, 3601] {
            settings.session_usage_sync_interval_secs = illegal;
            let error = validate_settings(&settings).unwrap_err();
            assert!(error.contains("5-3600"), "{error}");
            assert!(error.contains(&illegal.to_string()), "{error}");
        }
    }

    #[test]
    fn format_listen_base_url_brackets_bare_ipv6_literals() {
        assert_eq!(
            format_listen_base_url("127.0.0.1", 37123),
            "http://127.0.0.1:37123"
        );
        assert_eq!(format_listen_base_url("::1", 37123), "http://[::1]:37123");
        assert_eq!(format_listen_base_url("[::1]", 37123), "http://[::1]:37123");
    }

    #[test]
    fn claude_safeguards_validation_rejects_long_control_and_out_of_range_timeout() {
        let mut settings = ProxyGatewaySettings::default();
        assert!(validate_settings(&settings).is_ok());

        settings.claude_safeguards_classifier_model = "a".repeat(257);
        let error = validate_settings(&settings).unwrap_err();
        assert!(error.contains("256"), "{error}");

        settings.claude_safeguards_classifier_model = "model\u{0007}name".to_string();
        let error = validate_settings(&settings).unwrap_err();
        assert!(error.contains("control"), "{error}");

        // Empty model is allowed even while the guard is enabled.
        settings.claude_safeguards_classifier_model = String::new();
        settings.claude_safeguards_enabled = true;
        assert!(validate_settings(&settings).is_ok());

        for (timeout, expected) in [
            (5_u64, None),
            (120, None),
            (4, Some("5-120")),
            (121, Some("5-120")),
        ] {
            settings.claude_safeguards_timeout_secs = timeout;
            match expected {
                Some(fragment) => {
                    let error = validate_settings(&settings).unwrap_err();
                    assert!(error.contains(fragment), "{error}");
                    assert!(error.contains(&timeout.to_string()), "{error}");
                }
                None => assert!(validate_settings(&settings).is_ok()),
            }
        }
    }
}
