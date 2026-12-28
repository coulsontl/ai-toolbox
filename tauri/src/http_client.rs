//! Unified HTTP Client Module
//!
//! Provides HTTP client creation with automatic proxy configuration.
//! All HTTP requests in the application should use this module to ensure
//! they respect the user's proxy settings.
//!
//! # Usage
//!
//! ```rust,no_run
//! use ai_toolbox_lib::{http_client, SqliteDbState};
//!
//! # async fn demo(state: &SqliteDbState) -> Result<(), String> {
//! // Create client with automatic proxy configuration (30s timeout)
//! let client = http_client::client(state).await?;
//!
//! // Create client with custom timeout
//! let client = http_client::client_with_timeout(state, 60).await?;
//!
//! // Bypass proxy (special cases only)
//! let direct_client = http_client::create_client_no_proxy(30)?;
//! # let _ = (client, direct_client);
//! # Ok(())
//! # }
//! ```

use reqwest::{Client, Proxy};
use std::time::Duration;

use crate::db::SqliteDbState;
use crate::settings::proxy_pool::{
    ProxySelection, ProxyTestResult, DEFAULT_PROXY_TEST_URL,
};
use crate::settings::store::load_settings_from_sqlite_state;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    Direct,
    Custom,
    System,
}

impl ProxyMode {
    pub fn parse(value: &str) -> Self {
        match value {
            "direct" => Self::Direct,
            "custom" => Self::Custom,
            _ => Self::System,
        }
    }
}

/// Create an HTTP client with automatic proxy configuration.
///
/// This is the primary function for making HTTP requests.
/// Proxy settings are automatically applied from user settings.
///
/// # Arguments
/// * `db_state` - Database state to read proxy settings from
///
/// # Returns
/// A configured reqwest::Client with 30 second timeout
///
/// # Example
/// ```rust,no_run
/// use ai_toolbox_lib::{http_client, SqliteDbState};
///
/// # async fn demo(state: &SqliteDbState) -> Result<(), String> {
/// let client = http_client::client(state).await?;
/// let response = client
///     .get("https://api.example.com")
///     .send()
///     .await
///     .map_err(|error| error.to_string())?;
/// # let _ = response;
/// # Ok(())
/// # }
/// ```
pub async fn client(db_state: &SqliteDbState) -> Result<Client, String> {
    client_with_timeout(db_state, 30).await
}

/// Create an HTTP client with custom timeout.
///
/// # Arguments
/// * `db_state` - Database state to read proxy settings from
/// * `timeout_secs` - Request timeout in seconds
///
/// # Returns
/// A configured reqwest::Client
///
/// # Example
/// ```rust,no_run
/// use ai_toolbox_lib::{http_client, SqliteDbState};
///
/// # async fn demo(state: &SqliteDbState) -> Result<(), String> {
/// let client = http_client::client_with_timeout(state, 60).await?;
/// # let _ = client;
/// # Ok(())
/// # }
/// ```
pub async fn client_with_timeout(
    db_state: &SqliteDbState,
    timeout_secs: u64,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client(proxy_mode, &proxy_url, Some(timeout_secs), false)
}

/// Create an HTTP client with separate connect and total timeouts while
/// honoring the user's proxy settings. Used by large asset downloads (for
/// example the optional ONNX Runtime) where a long but healthy transfer must
/// not be aborted by the default request timeout.
pub async fn client_with_connect_and_total_timeout(
    db_state: &SqliteDbState,
    connect_timeout_secs: u64,
    timeout_secs: u64,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client_with_connect_and_total_timeout(
        proxy_mode,
        &proxy_url,
        connect_timeout_secs,
        timeout_secs,
    )
}

fn build_client_with_connect_and_total_timeout(
    proxy_mode: ProxyMode,
    proxy_url: &str,
    connect_timeout_secs: u64,
    timeout_secs: u64,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .connect_timeout(Duration::from_secs(connect_timeout_secs))
        .timeout(Duration::from_secs(timeout_secs))
        // Downloads are verified byte-for-byte against a pinned SHA-256; a
        // transformed (decompressed) body would never match.
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate();
    match proxy_mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            if proxy_url.is_empty() {
                return Err("Custom proxy mode requires a proxy URL".to_string());
            }
            if let Some(proxy) = build_proxy(proxy_url)? {
                builder = builder.proxy(proxy);
            }
        }
        ProxyMode::System => {}
    }
    builder
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Create an HTTP client with separate connect and per-read timeouts while
/// honoring the user's proxy settings.
///
/// There is no overall request timeout here: the read timeout also applies
/// while waiting for the response headers, then bounds how long each body read
/// may wait for more data and resets after every read.
/// This suits large or slow downloads that keep flowing (such as the 7+ MB
/// models.dev catalog): a stalled transfer still fails, while a healthy
/// transfer is not cut off by a wall-clock budget. Automatic response
/// decompression stays enabled (unlike
/// [`client_with_connect_and_total_timeout`], which is for downloads verified
/// byte-for-byte against a checksum).
pub async fn client_with_connect_and_read_timeout(
    db_state: &SqliteDbState,
    connect_timeout_secs: u64,
    read_timeout_secs: u64,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    let mut builder = Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .connect_timeout(Duration::from_secs(connect_timeout_secs))
        .read_timeout(Duration::from_secs(read_timeout_secs));
    match proxy_mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            if proxy_url.is_empty() {
                return Err("Custom proxy mode requires a proxy URL".to_string());
            }
            if let Some(proxy) = build_proxy(&proxy_url)? {
                builder = builder.proxy(proxy);
            }
        }
        ProxyMode::System => {}
    }
    builder
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Create an HTTP client with custom timeout and disabled automatic response decompression.
///
/// Use this for compatibility workarounds when an upstream gateway mishandles
/// compressed responses for specific clients or platforms.
pub async fn client_with_timeout_no_compression(
    db_state: &SqliteDbState,
    timeout_secs: u64,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client(proxy_mode, &proxy_url, Some(timeout_secs), true)
}

/// Send chargeable generation requests once, even on retryable HTTP/2 errors
/// or redirects that would replay the POST.
pub async fn client_for_single_image_request(
    db_state: &SqliteDbState,
    timeout_secs: u64,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client_for_transport(
        proxy_mode,
        &proxy_url,
        Some(timeout_secs),
        true,
        Transport::SingleRequest,
    )
}

/// Streaming-oriented HTTP client: no overall request timeout so long-lived SSE
/// bodies are not cut off after a fixed wall-clock budget. Connect timeout still
/// applies; first-byte and per-chunk idle timeouts are enforced by callers.
pub async fn client_streaming_no_compression(db_state: &SqliteDbState) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client(proxy_mode, &proxy_url, None, true)
}

/// WebSocket upgrades use the same proxy/TLS policy, without redirects or a
/// total request timeout that could cut off the upgraded connection.
pub async fn client_websocket_handshake(db_state: &SqliteDbState) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = get_proxy_from_settings(db_state).await?;
    build_client_for_transport(proxy_mode, &proxy_url, None, true, Transport::WebSocket)
}

/// Build an HTTP client with explicit proxy URL.
///
/// This is an internal function. Business code should use `client()` or `client_with_timeout()`.
///
/// # Arguments
/// * `proxy_mode` - Proxy mode selected by user
/// * `proxy_url` - Proxy URL (e.g., "http://proxy.com:8080" or "socks5://proxy.com:1080")
///                 Only used when proxy_mode is custom
/// * `timeout_secs` - Request timeout in seconds
///
/// # Returns
/// A configured reqwest::Client
///
/// # Proxy Priority
/// 1. direct: explicitly disable all proxies (including system proxy)
/// 2. custom: use user-configured proxy
/// 3. system: use system proxy (Windows/macOS) or env vars (Linux)
fn build_client(
    proxy_mode: ProxyMode,
    proxy_url: &str,
    timeout_secs: Option<u64>,
    disable_content_decoding: bool,
) -> Result<Client, String> {
    build_client_for_transport(
        proxy_mode,
        proxy_url,
        timeout_secs,
        disable_content_decoding,
        Transport::Default,
    )
}

enum Transport {
    Default,
    WebSocket,
    SingleRequest,
}

fn build_client_for_transport(
    proxy_mode: ProxyMode,
    proxy_url: &str,
    timeout_secs: Option<u64>,
    disable_content_decoding: bool,
    transport: Transport,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers();
    builder = match transport {
        Transport::Default => builder,
        Transport::WebSocket => builder
            .http1_only()
            .redirect(reqwest::redirect::Policy::none()),
        Transport::SingleRequest => builder
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none()),
    };
    if let Some(timeout_secs) = timeout_secs {
        builder = builder.timeout(Duration::from_secs(timeout_secs));
    } else {
        // Streaming clients: keep connect bounded, leave body open for idle/first-byte control.
        builder = builder.connect_timeout(Duration::from_secs(30));
    }

    if disable_content_decoding {
        builder = builder.no_gzip().no_brotli().no_zstd().no_deflate();
    }

    match proxy_mode {
        ProxyMode::Direct => {
            // User explicitly chose direct connection - bypass all proxies including system proxy
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            if proxy_url.is_empty() {
                return Err("Custom proxy mode requires a proxy URL".to_string());
            }
            if let Some(proxy) = build_proxy(proxy_url)? {
                builder = builder.proxy(proxy);
            }
        }
        ProxyMode::System => {}
    }
    // In system mode, reqwest automatically detects system proxy or environment proxies

    builder
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Create an HTTP client without proxy (bypass proxy settings).
///
/// Use this only when you explicitly need to bypass proxy settings.
///
/// # Arguments
/// * `timeout_secs` - Request timeout in seconds
///
/// # Returns
/// A reqwest::Client without proxy
pub fn create_client_no_proxy(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .timeout(Duration::from_secs(timeout_secs))
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .no_proxy()
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Create an HTTP client that honors system / environment proxy without
/// requiring a `SqliteDbState`.
///
/// Unlike `create_client_no_proxy`, this does **not** call `.no_proxy()`, so
/// reqwest reads `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` from the
/// environment. This is the recovery-mode client used when the database is not
/// available (e.g. startup "schema too new" path) and the in-app proxy config
/// cannot be read. `use_rustls_tls()` is retained per the global TLS rule.
///
/// # Arguments
/// * `timeout_secs` - Request timeout in seconds
///
/// # Returns
/// A reqwest::Client that respects environment proxy settings
/// Create a loopback HTTP client with redirects disabled.
///
/// Used for the local OAuth callback replay: no proxy, a hard timeout, and
/// redirects are never followed so a local response cannot bounce the server
/// to another host.
pub fn create_client_no_proxy_no_redirect(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .timeout(Duration::from_secs(timeout_secs))
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

pub fn create_client_with_env_proxy(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .timeout(Duration::from_secs(timeout_secs))
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Environment-proxy variant of [`create_client_with_connect_and_total_timeout`],
/// used when a download runs before the database state is available.
pub fn create_client_with_env_proxy_and_connect_timeout(
    connect_timeout_secs: u64,
    timeout_secs: u64,
) -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .connect_timeout(Duration::from_secs(connect_timeout_secs))
        .timeout(Duration::from_secs(timeout_secs))
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// Test proxy connectivity by making a request to a test URL.
///
/// This function is used by the settings page to validate proxy configuration.
///
/// # Arguments
/// * `proxy_url` - Proxy URL to test
///
/// # Returns
/// Ok(()) if connection successful, Err with message otherwise
pub async fn test_proxy(proxy_url: &str) -> Result<(), String> {
    if proxy_url.is_empty() {
        return Err("Proxy URL is empty".to_string());
    }

    // Create client with custom proxy mode
    let client = build_client(ProxyMode::Custom, proxy_url, Some(10), false)?;

    // Test with httpbin.org - it's designed for testing HTTP clients
    let response = client
        .get("https://httpbin.org/ip")
        .send()
        .await
        .map_err(|e| format!("Proxy connection failed: {}", e))?;

    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "Proxy test failed with status: {}",
            response.status()
        ))
    }
}

/// Read proxy settings from database.
///
/// This is a public function that can be used by any module needing proxy configuration.
/// Returns (proxy_mode, proxy_url) tuple.
///
/// # Arguments
/// * `db_state` - Database state to read proxy settings from
///
/// # Returns
/// Tuple of (proxy_mode, proxy_url)
pub async fn get_proxy_from_settings(
    db_state: &SqliteDbState,
) -> Result<(ProxyMode, String), String> {
    let settings = load_settings_from_sqlite_state(db_state)?;
    let proxy_mode = ProxyMode::parse(&settings.proxy_mode);
    if proxy_mode == ProxyMode::Custom {
        if let Some(active_proxy_id) = settings
            .active_proxy_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let profile =
                crate::settings::proxy_pool::find_proxy_profile_by_id(db_state, active_proxy_id)?;
            return match profile {
                Some(profile) if profile.enabled => Ok((ProxyMode::Custom, profile.to_url())),
                _ => Err(format!(
                    "Active proxy profile '{active_proxy_id}' is disabled or not found"
                )),
            };
        }
        return Ok((ProxyMode::Custom, settings.proxy_url));
    }
    Ok((proxy_mode, settings.proxy_url))
}

/// Resolve a channel/account proxy selection into a concrete mode/URL pair.
///
/// `inherit` keeps the parent's effective proxy when provided; otherwise the
/// global app proxy settings apply.
pub async fn resolve_proxy_selection(
    db_state: &SqliteDbState,
    selection: Option<&ProxySelection>,
    inherit: Option<(ProxyMode, String)>,
) -> Result<(ProxyMode, String), String> {
    let Some(selection) = selection else {
        return match inherit {
            Some(resolved) => Ok(resolved),
            None => get_proxy_from_settings(db_state).await,
        };
    };
    match selection.mode.trim().to_ascii_lowercase().as_str() {
        "" | "inherit" => match inherit {
            Some(resolved) => Ok(resolved),
            None => get_proxy_from_settings(db_state).await,
        },
        "system" => Ok((ProxyMode::System, String::new())),
        "direct" => Ok((ProxyMode::Direct, String::new())),
        "profile" => {
            let profile_id = selection
                .proxy_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "Proxy selection mode 'profile' requires a proxy id".to_string())?;
            let profile =
                crate::settings::proxy_pool::find_proxy_profile_by_id(db_state, profile_id)?;
            match profile {
                Some(profile) if profile.enabled => Ok((ProxyMode::Custom, profile.to_url())),
                _ => Err(format!(
                    "Selected proxy profile '{profile_id}' is disabled or not found"
                )),
            }
        }
        other => Err(format!("Invalid proxy selection mode '{other}'")),
    }
}

/// Build an HTTP client with an explicit proxy mode/URL.
pub fn client_with_proxy(
    proxy_mode: ProxyMode,
    proxy_url: &str,
    timeout_secs: u64,
    disable_content_decoding: bool,
) -> Result<Client, String> {
    build_client(
        proxy_mode,
        proxy_url,
        Some(timeout_secs),
        disable_content_decoding,
    )
}

/// Build a streaming HTTP client with an explicit proxy mode/URL.
pub fn client_streaming_with_proxy(
    proxy_mode: ProxyMode,
    proxy_url: &str,
) -> Result<Client, String> {
    build_client(proxy_mode, proxy_url, None, true)
}

/// Build an HTTP client honoring a channel/account proxy selection.
pub async fn client_with_proxy_selection(
    db_state: &SqliteDbState,
    selection: Option<&ProxySelection>,
    timeout_secs: u64,
    disable_content_decoding: bool,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = resolve_proxy_selection(db_state, selection, None).await?;
    client_with_proxy(proxy_mode, &proxy_url, timeout_secs, disable_content_decoding)
}

/// Build a streaming HTTP client honoring a channel/account proxy selection.
pub async fn client_streaming_with_proxy_selection(
    db_state: &SqliteDbState,
    selection: Option<&ProxySelection>,
) -> Result<Client, String> {
    let (proxy_mode, proxy_url) = resolve_proxy_selection(db_state, selection, None).await?;
    client_streaming_with_proxy(proxy_mode, &proxy_url)
}

/// Read the operating system's configured proxy URL, if any.
///
/// Windows reads the current user's Internet Settings registry key first and
/// falls back to environment variables; other platforms read the standard
/// `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` environment variables.
pub fn read_system_proxy_url() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        if let Some(url) = read_windows_registry_proxy_url() {
            return Some(url);
        }
    }
    read_env_proxy_url()
}

fn read_env_proxy_url() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        let Ok(raw) = std::env::var(key) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        return Some(ensure_proxy_scheme(trimmed, "http"));
    }
    None
}

fn ensure_proxy_scheme(value: &str, default_scheme: &str) -> String {
    let trimmed = value.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("{default_scheme}://{trimmed}")
    }
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_proxy_server(server: &str) -> Option<String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('=') {
        let mut http_proxy: Option<String> = None;
        let mut https_proxy: Option<String> = None;
        let mut socks_proxy: Option<String> = None;
        for part in trimmed.split(';') {
            let Some((name, value)) = part.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match name.trim().to_ascii_lowercase().as_str() {
                "https" => https_proxy = Some(value.to_string()),
                "http" => http_proxy = Some(value.to_string()),
                "socks" => socks_proxy = Some(value.to_string()),
                _ => {}
            }
        }
        if let Some(value) = https_proxy.or(http_proxy) {
            return Some(ensure_proxy_scheme(&value, "http"));
        }
        if let Some(value) = socks_proxy {
            return Some(ensure_proxy_scheme(&value, "socks5"));
        }
        return None;
    }
    Some(ensure_proxy_scheme(trimmed, "http"))
}

#[cfg(target_os = "windows")]
fn read_windows_registry_proxy_url() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let settings = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        .ok()?;
    let enabled: u32 = settings.get_value("ProxyEnable").unwrap_or(0);
    if enabled == 0 {
        return None;
    }
    let server: String = settings.get_value("ProxyServer").ok()?;
    parse_windows_proxy_server(&server)
}

/// Convert an app/system proxy configuration into the proxy URL a Bun plugin
/// host accepts. SOCKS5 endpoints are exposed through the local HTTP bridge;
/// unsupported schemes resolve to an empty string (direct).
pub async fn resolve_bun_proxy_url(
    proxy_mode: ProxyMode,
    proxy_url: &str,
) -> Result<String, String> {
    match proxy_mode {
        ProxyMode::Direct => Ok(String::new()),
        ProxyMode::System => match read_system_proxy_url() {
            Some(url) => normalize_bun_proxy_url(&url).await,
            None => Ok(String::new()),
        },
        ProxyMode::Custom => normalize_bun_proxy_url(proxy_url).await,
    }
}

async fn normalize_bun_proxy_url(proxy_url: &str) -> Result<String, String> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let normalized = normalize_proxy_url(trimmed);
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("socks5://") || lower.starts_with("socks5h://") {
        crate::proxy_bridge::ensure_http_bridge_for_socks5(&normalized).await
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        Ok(normalized)
    } else {
        Ok(String::new())
    }
}

/// Probe one proxy URL against a target URL and report latency / failure info.
pub async fn test_proxy_url_with_target(proxy_url: &str, test_url: &str) -> ProxyTestResult {
    let tested_at = chrono::Utc::now().to_rfc3339();
    let proxy_url = proxy_url.trim();
    if proxy_url.is_empty() {
        return ProxyTestResult {
            ok: false,
            latency_ms: None,
            error: Some("Proxy URL is empty".to_string()),
            tested_at,
        };
    }
    let target = test_url.trim();
    let target = if target.is_empty() {
        DEFAULT_PROXY_TEST_URL
    } else {
        target
    };
    let client = match build_client(ProxyMode::Custom, proxy_url, Some(15), false) {
        Ok(client) => client,
        Err(error) => {
            return ProxyTestResult {
                ok: false,
                latency_ms: None,
                error: Some(error),
                tested_at,
            }
        }
    };
    let started = std::time::Instant::now();
    match client.get(target).send().await {
        Ok(response) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let status = response.status();
            if status.is_success() || status.is_redirection() {
                ProxyTestResult {
                    ok: true,
                    latency_ms: Some(latency_ms),
                    error: None,
                    tested_at,
                }
            } else {
                ProxyTestResult {
                    ok: false,
                    latency_ms: Some(latency_ms),
                    error: Some(format!("Proxy test failed with status: {status}")),
                    tested_at,
                }
            }
        }
        Err(error) => ProxyTestResult {
            ok: false,
            latency_ms: None,
            error: Some(format!("Proxy connection failed: {}", error.without_url())),
            tested_at,
        },
    }
}

/// Build a reqwest::Proxy from URL string.
///
/// Supports:
/// - HTTP proxy: http://[user:pass@]host:port
/// - HTTPS proxy: https://[user:pass@]host:port
/// - SOCKS5 proxy: socks5://[user:pass@]host:port (sent to reqwest as socks5h://)
/// - SOCKS5 remote DNS proxy: socks5h://[user:pass@]host:port
///
/// Auto-detects protocol from URL scheme.
fn build_proxy(url: &str) -> Result<Option<Proxy>, String> {
    if url.is_empty() {
        return Ok(None);
    }

    let normalized_url = normalize_proxy_url(url);
    // reqwest resolves `socks5://` targets locally and only sends the IP to the
    // proxy, so domain-based routing never matches and polluted or IPv6-first
    // DNS answers break the connection. `socks5h://` and HTTP(S) proxies let the
    // proxy resolve the hostname, so unify on remote DNS. The saved proxy URL
    // keeps its original scheme; only the URL handed to reqwest is rewritten.
    let proxy_url = with_socks5_remote_dns(&normalized_url);

    // Use Proxy::all() to apply proxy to all protocols (HTTP and HTTPS)
    let proxy = Proxy::all(&proxy_url).map_err(|error| {
        format!(
            "Invalid proxy URL '{}': {}",
            redacted_proxy_url(url),
            error.without_url()
        )
    })?;

    Ok(Some(proxy))
}

/// Proxy URLs may carry `user:password@`; never echo that userinfo in an
/// error message that can reach logs or the UI.
fn redacted_proxy_url(url: &str) -> String {
    match reqwest::Url::parse(&normalize_proxy_url(url)) {
        Ok(parsed) => format!(
            "{}://{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or("<invalid host>")
        ),
        Err(_) => "<invalid proxy URL>".to_string(),
    }
}

/// Normalize proxy URL by ensuring it has a scheme.
///
/// If no scheme is provided, defaults to http://
fn normalize_proxy_url(url: &str) -> String {
    let url_lower = url.to_lowercase();

    if url_lower.starts_with("http://")
        || url_lower.starts_with("https://")
        || url_lower.starts_with("socks5://")
        || url_lower.starts_with("socks5h://")
    {
        url.to_string()
    } else {
        // Default to http:// if no scheme provided
        format!("http://{}", url)
    }
}

/// Upgrade a `socks5://` proxy URL to `socks5h://` so reqwest leaves target
/// hostname resolution to the proxy.
///
/// The scheme match is case-insensitive; `socks5h://` and every other scheme
/// are returned unchanged. Credentials, host, port and path are preserved.
/// This only affects the URL handed to reqwest; saved proxy settings keep
/// their original scheme.
pub(crate) fn with_socks5_remote_dns(proxy_url: &str) -> String {
    const SOCKS5_PREFIX: &str = "socks5://";
    if proxy_url.len() >= SOCKS5_PREFIX.len()
        && proxy_url.as_bytes()[..SOCKS5_PREFIX.len()]
            .eq_ignore_ascii_case(SOCKS5_PREFIX.as_bytes())
    {
        format!("socks5h://{}", &proxy_url[SOCKS5_PREFIX.len()..])
    } else {
        proxy_url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_proxy_url() {
        assert_eq!(
            normalize_proxy_url("proxy.example.com:8080"),
            "http://proxy.example.com:8080"
        );
        assert_eq!(
            normalize_proxy_url("http://proxy.example.com:8080"),
            "http://proxy.example.com:8080"
        );
        assert_eq!(
            normalize_proxy_url("HTTP://proxy.example.com:8080"),
            "HTTP://proxy.example.com:8080"
        );
        assert_eq!(
            normalize_proxy_url("socks5://proxy.example.com:1080"),
            "socks5://proxy.example.com:1080"
        );
        assert_eq!(
            normalize_proxy_url("user:pass@proxy.example.com:8080"),
            "http://user:pass@proxy.example.com:8080"
        );
    }

    #[test]
    fn proxy_errors_redact_userinfo() {
        assert_eq!(
            redacted_proxy_url("http://user:secret@proxy.example.com:8080"),
            "http://proxy.example.com"
        );
        assert_eq!(redacted_proxy_url("not a url"), "<invalid proxy URL>");
    }

    #[test]
    fn test_build_proxy_empty() {
        let result = build_proxy("");
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn test_build_proxy_http() {
        let result = build_proxy("http://proxy.example.com:8080");
        assert!(result.is_ok());
        assert!(result.unwrap().is_some());
    }

    #[test]
    fn test_build_proxy_socks5() {
        let result = build_proxy("socks5://proxy.example.com:1080");
        assert!(result.is_ok());
        assert!(result.unwrap().is_some());
    }

    #[test]
    fn test_build_proxy_with_auth() {
        let result = build_proxy("http://user:password@proxy.example.com:8080");
        assert!(result.is_ok());
        assert!(result.unwrap().is_some());
    }

    #[test]
    fn with_socks5_remote_dns_upgrades_only_socks5() {
        assert_eq!(
            with_socks5_remote_dns("socks5://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            with_socks5_remote_dns("SOCKS5://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            with_socks5_remote_dns("socks5://user:pass@proxy.example.com:1080"),
            "socks5h://user:pass@proxy.example.com:1080"
        );
        assert_eq!(
            with_socks5_remote_dns("socks5h://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            with_socks5_remote_dns("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            with_socks5_remote_dns("https://proxy.example.com:443"),
            "https://proxy.example.com:443"
        );
    }

    #[test]
    fn test_build_proxy_socks5_variants() {
        for url in [
            "socks5://proxy.example.com:1080",
            "SOCKS5://proxy.example.com:1080",
            "socks5://user:password@proxy.example.com:1080",
            "socks5h://proxy.example.com:1080",
        ] {
            assert!(build_proxy(url).unwrap().is_some(), "{url}");
        }
    }

    #[test]
    fn invalid_socks5_proxy_url_error_redacts_credentials() {
        let error = build_proxy("socks5://user:secretpass@127.0.0.1:invalid")
            .expect_err("invalid port should be rejected");
        assert!(error.contains("Invalid proxy URL"), "{error}");
        assert!(!error.contains("secretpass"), "{error}");
    }

    async fn start_mock_socks5_proxy(
        expected_auth: Option<(String, String)>,
        expected_connections: usize,
    ) -> (
        u16,
        tokio::sync::mpsc::UnboundedReceiver<(Option<(String, String)>, String)>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let handle = tokio::spawn(async move {
            for _ in 0..expected_connections {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut greeting = [0u8; 2];
                stream.read_exact(&mut greeting).await.unwrap();
                let mut methods = vec![0u8; greeting[1] as usize];
                stream.read_exact(&mut methods).await.unwrap();
                let wants_auth = expected_auth.is_some();
                if wants_auth && !methods.contains(&0x02) {
                    stream.write_all(&[0x05, 0xff]).await.unwrap();
                    continue;
                }
                stream
                    .write_all(&[0x05, if wants_auth { 0x02 } else { 0x00 }])
                    .await
                    .unwrap();
                let mut auth = None;
                if wants_auth {
                    let mut auth_header = [0u8; 2];
                    stream.read_exact(&mut auth_header).await.unwrap();
                    let mut username = vec![0u8; auth_header[1] as usize];
                    stream.read_exact(&mut username).await.unwrap();
                    let mut password_len = [0u8; 1];
                    stream.read_exact(&mut password_len).await.unwrap();
                    let mut password = vec![0u8; password_len[0] as usize];
                    stream.read_exact(&mut password).await.unwrap();
                    let username = String::from_utf8(username).unwrap();
                    let password = String::from_utf8(password).unwrap();
                    let expected = expected_auth.as_ref().unwrap();
                    let accepted =
                        auth_header[0] == 0x01 && username == expected.0 && password == expected.1;
                    stream
                        .write_all(&[0x01, if accepted { 0x00 } else { 0x01 }])
                        .await
                        .unwrap();
                    if !accepted {
                        continue;
                    }
                    auth = Some((username, password));
                }
                let mut request_header = [0u8; 4];
                stream.read_exact(&mut request_header).await.unwrap();
                assert_eq!(request_header[0], 0x05);
                assert_eq!(request_header[1], 0x01);
                assert_eq!(
                    request_header[3], 0x03,
                    "expected a domain in SOCKS5 CONNECT"
                );
                let mut domain_len = [0u8; 1];
                stream.read_exact(&mut domain_len).await.unwrap();
                let mut domain = vec![0u8; domain_len[0] as usize];
                stream.read_exact(&mut domain).await.unwrap();
                let mut port_bytes = [0u8; 2];
                stream.read_exact(&mut port_bytes).await.unwrap();
                let _ = sender.send((auth, String::from_utf8(domain).unwrap()));
                // Refuse CONNECT so clients fail fast; the test only inspects
                // the SOCKS5 handshake.
                let _ = stream
                    .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
            }
        });
        (port, receiver, handle)
    }

    #[tokio::test]
    async fn socks5_global_and_test_clients_send_target_hostname_to_proxy() {
        let (port, mut seen, server) = start_mock_socks5_proxy(None, 2).await;

        let global_proxy = format!("socks5://127.0.0.1:{port}");
        let client = build_client(ProxyMode::Custom, &global_proxy, Some(5), false).unwrap();
        let _ = client
            .head("https://localhost/")
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        let (auth, host) = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("global client handshake timed out")
            .expect("global client handshake was not recorded");
        assert!(auth.is_none());
        assert_eq!(host, "localhost");

        let test_proxy_url = format!("SOCKS5://127.0.0.1:{port}");
        let error = test_proxy(&test_proxy_url)
            .await
            .expect_err("mock proxy refuses CONNECT");
        assert!(error.starts_with("Proxy connection failed:"), "{error}");
        let (auth, host) = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("proxy test handshake timed out")
            .expect("proxy test handshake was not recorded");
        assert!(auth.is_none());
        assert_eq!(host, "httpbin.org");

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn authenticated_socks5_proxy_url_uses_remote_dns() {
        let expected_auth = ("alice".to_string(), "secret".to_string());
        let (port, mut seen, server) =
            start_mock_socks5_proxy(Some(expected_auth.clone()), 1).await;
        let proxy_url = format!("socks5://alice:secret@127.0.0.1:{port}");
        let result = test_proxy_url_with_target(&proxy_url, "https://localhost/").await;
        assert!(!result.ok);
        let error = result.error.expect("connection error");
        assert!(error.starts_with("Proxy connection failed:"), "{error}");

        let (auth, host) = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("authenticated proxy handshake timed out")
            .expect("authenticated proxy handshake was not recorded");
        assert_eq!(auth, Some(expected_auth));
        assert_eq!(host, "localhost");

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn windows_proxy_server_values_are_parsed_with_scheme() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891").as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080").as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            parse_windows_proxy_server("https://proxy.example.test:8443").as_deref(),
            Some("https://proxy.example.test:8443")
        );
        assert_eq!(parse_windows_proxy_server("   "), None);
    }

    #[tokio::test]
    async fn proxy_selection_resolves_profiles_and_overrides() {
        use crate::settings::proxy_pool::{
            save_proxy_profile, SaveProxyProfileInput,
        };
        use crate::settings::store::{
            load_settings_from_sqlite_state, save_settings_to_sqlite_state,
        };

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let profile = save_proxy_profile(
            &db,
            SaveProxyProfileInput {
                id: None,
                name: "Pool".to_string(),
                protocol: "http".to_string(),
                host: "pool.example.test".to_string(),
                port: 8080,
                username: None,
                password: None,
                enabled: Some(true),
            },
        )
        .unwrap();

        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.proxy_mode = "custom".to_string();
        settings.active_proxy_id = Some(profile.id.clone());
        save_settings_to_sqlite_state(&db, &settings).unwrap();

        // Global custom settings resolve through the active profile.
        assert_eq!(
            get_proxy_from_settings(&db).await.unwrap(),
            (ProxyMode::Custom, "http://pool.example.test:8080".to_string())
        );

        // Inherit / None follow the global setting unless the caller supplies one.
        assert_eq!(
            resolve_proxy_selection(&db, None, None).await.unwrap(),
            (ProxyMode::Custom, "http://pool.example.test:8080".to_string())
        );
        assert_eq!(
            resolve_proxy_selection(
                &db,
                Some(&ProxySelection::inherit()),
                Some((ProxyMode::Direct, String::new()))
            )
            .await
            .unwrap(),
            (ProxyMode::Direct, String::new())
        );
        assert_eq!(
            resolve_proxy_selection(&db, Some(&ProxySelection::direct()), None)
                .await
                .unwrap(),
            (ProxyMode::Direct, String::new())
        );
        assert_eq!(
            resolve_proxy_selection(&db, Some(&ProxySelection::system()), None)
                .await
                .unwrap(),
            (ProxyMode::System, String::new())
        );
        assert_eq!(
            resolve_proxy_selection(&db, Some(&ProxySelection::profile(&profile.id)), None)
                .await
                .unwrap(),
            (ProxyMode::Custom, "http://pool.example.test:8080".to_string())
        );

        // Legacy fallback when no active profile id is set.
        settings.active_proxy_id = None;
        settings.proxy_url = "http://legacy.example.test:3128".to_string();
        save_settings_to_sqlite_state(&db, &settings).unwrap();
        assert_eq!(
            get_proxy_from_settings(&db).await.unwrap(),
            (ProxyMode::Custom, "http://legacy.example.test:3128".to_string())
        );

        // Disabled or missing profiles produce the documented error.
        crate::settings::proxy_pool::toggle_proxy_profile(&db, &profile.id, false).unwrap();
        let error = resolve_proxy_selection(
            &db,
            Some(&ProxySelection::profile(&profile.id)),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            format!("Selected proxy profile '{}' is disabled or not found", profile.id)
        );
    }

    #[tokio::test]
    async fn disabled_or_missing_active_proxy_profile_does_not_fallback_to_legacy_url() {
        use crate::settings::proxy_pool::{
            save_proxy_profile, toggle_proxy_profile, SaveProxyProfileInput,
        };
        use crate::settings::store::{
            load_settings_from_sqlite_state, save_settings_to_sqlite_state,
        };

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let profile = save_proxy_profile(
            &db,
            SaveProxyProfileInput {
                id: None,
                name: "Active".to_string(),
                protocol: "http".to_string(),
                host: "active.example.test".to_string(),
                port: 8080,
                username: None,
                password: None,
                enabled: Some(true),
            },
        )
        .unwrap();

        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.proxy_mode = "custom".to_string();
        settings.active_proxy_id = Some(profile.id.clone());
        settings.proxy_url = "http://legacy.example.test:3128".to_string();
        save_settings_to_sqlite_state(&db, &settings).unwrap();

        assert_eq!(
            get_proxy_from_settings(&db).await.unwrap(),
            (
                ProxyMode::Custom,
                "http://active.example.test:8080".to_string()
            )
        );

        toggle_proxy_profile(&db, &profile.id, false).unwrap();
        let disabled_error = get_proxy_from_settings(&db).await.unwrap_err();
        assert_eq!(
            disabled_error,
            format!("Active proxy profile '{}' is disabled or not found", profile.id)
        );

        settings.active_proxy_id = Some("missing-profile-id".to_string());
        save_settings_to_sqlite_state(&db, &settings).unwrap();
        let missing_error = get_proxy_from_settings(&db).await.unwrap_err();
        assert_eq!(
            missing_error,
            "Active proxy profile 'missing-profile-id' is disabled or not found"
        );
    }

    #[tokio::test]
    async fn proxy_test_reports_empty_proxy_error() {
        let result = test_proxy_url_with_target("", DEFAULT_PROXY_TEST_URL).await;
        assert!(!result.ok);
        assert!(result.error.is_some());
        assert!(!result.tested_at.is_empty());
    }
}
