//! Allow-listed outbound HTTP for plugin extensions.
//!
//! A tab runs sandboxed with `connect-src 'none'`; the only way out is this
//! proxy. It re-checks the plugin record, its `net:fetch` permission and every
//! target host against `aiToolbox.net.allowHosts`. Redirects are followed
//! manually (at most five hops) and each hop is validated again, so a 302 can
//! never walk an allow-listed host into an arbitrary destination.
//!
//! The client follows the app's custom proxy like the rest of the plugin
//! system, except for loopback hosts (`localhost`, `127.0.0.1`, `::1`), which
//! always connect directly.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::db::SqliteDbState;

use super::store;
use super::types::InstalledPluginRecord;
use super::PluginManager;

pub const NET_FETCH_PERMISSION: &str = "net:fetch";

const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 120_000;

/// Headers a plugin may never forward: the HTTP stack (or the proxy) owns
/// them, and forwarding `host` would break the URL's own authority.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
];

/// One `net.fetch` request from a plugin tab.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionNetRequest {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_text: Option<String>,
    #[serde(default)]
    pub body_base64: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// `text` | `base64`; when absent the content type decides.
    #[serde(default)]
    pub response_type: Option<String>,
}

fn require_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))
}

fn require_permission(record: &InstalledPluginRecord) -> Result<(), String> {
    if !record
        .permissions
        .iter()
        .any(|permission| permission == NET_FETCH_PERMISSION)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{}' permission",
            record.display_name, NET_FETCH_PERMISSION
        ));
    }
    Ok(())
}

/// Lower-case host of a URL, without IPv6 brackets.
fn url_host(url: &Url) -> Option<String> {
    url.host_str().map(|host| {
        host.trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase()
    })
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// Whether `host` matches one allow-list entry.
///
/// An exact entry matches only itself; `*.example.com` matches
/// `a.example.com` and deeper names, never the bare `example.com`.
pub fn host_matches_allow_list(allow_hosts: &[String], host: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty() {
        return false;
    }
    allow_hosts.iter().any(|entry| {
        let entry = normalize_host(entry);
        if let Some(domain) = entry.strip_prefix("*.") {
            !domain.is_empty()
                && host.len() > domain.len() + 1
                && host.ends_with(&format!(".{domain}"))
        } else {
            host == entry
        }
    })
}

fn is_local_host(host: &str) -> bool {
    matches!(
        normalize_host(host).as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// Validate a URL for this plugin: `http`/`https` only and a declared host.
fn validate_fetch_url(url: &Url, allow_hosts: &[String]) -> Result<String, String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https URLs can be fetched".to_string());
    }
    let host = url_host(url)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "The URL is missing a host".to_string())?;
    if !host_matches_allow_list(allow_hosts, &host) {
        return Err(format!(
            "Host '{host}' is not in this plugin's net.allowHosts"
        ));
    }
    Ok(host)
}

fn parse_method(raw: Option<&str>) -> Result<Method, String> {
    let method = raw.unwrap_or("GET").trim().to_ascii_uppercase();
    match method.as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        "HEAD" => Ok(Method::HEAD),
        _ => Err(format!(
            "Unsupported HTTP method '{method}': GET, POST, PUT, PATCH, DELETE or HEAD"
        )),
    }
}

fn forwardable_headers(headers: &BTreeMap<String, String>) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() || FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value) else {
            continue;
        };
        map.insert(name, value);
    }
    map
}

fn request_body(request: &ExtensionNetRequest) -> Result<Option<Vec<u8>>, String> {
    if request.body_text.is_some() && request.body_base64.is_some() {
        return Err("Provide either body or bodyBase64, not both".to_string());
    }
    if let Some(text) = &request.body_text {
        let bytes = text.as_bytes().to_vec();
        if bytes.len() > MAX_BODY_BYTES {
            return Err("The request body is 10 MB at most".to_string());
        }
        return Ok(Some(bytes));
    }
    if let Some(encoded) = &request.body_base64 {
        if encoded.len() > MAX_BODY_BYTES * 4 / 3 + 1024 {
            return Err("The request body is 10 MB at most".to_string());
        }
        let bytes = BASE64
            .decode(encoded.trim())
            .map_err(|error| format!("The request body is not valid base64: {error}"))?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err("The request body is 10 MB at most".to_string());
        }
        return Ok(Some(bytes));
    }
    Ok(None)
}

fn normalize_net_proxy_url(proxy_url: &str) -> String {
    crate::http_client::with_socks5_remote_dns(proxy_url.trim())
}

fn build_client(proxy_url: &str, direct: bool, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        // Redirects are followed by hand so each hop is re-validated.
        .redirect(Policy::none())
        .timeout(timeout)
        // Pass-through fetch proxy: forward encoded bodies and headers unchanged.
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate();
    let normalized_proxy_url = normalize_net_proxy_url(proxy_url);
    if direct || normalized_proxy_url.is_empty() {
        builder = builder.no_proxy();
    } else {
        let proxy = reqwest::Proxy::all(&normalized_proxy_url)
            .map_err(|error| format!("Invalid app proxy URL: {error}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|error| format!("Failed to build the network client: {error}"))
}

fn response_is_binary(content_type: Option<&str>, response_type: Option<&str>) -> bool {
    match response_type.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("base64") => return true,
        Some("text") => return false,
        _ => {}
    }
    let Some(content_type) = content_type else {
        return false;
    };
    let content_type = content_type.to_ascii_lowercase();
    !(content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("x-www-form-urlencoded")
        || content_type.contains("graphql")
        || content_type.contains("csv")
        || content_type.contains("yaml"))
}

fn response_headers(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    let mut output = BTreeMap::new();
    for (name, value) in headers {
        let name = name.as_str().to_ascii_lowercase();
        let value = String::from_utf8_lossy(value.as_bytes()).to_string();
        output
            .entry(name)
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(&value);
            })
            .or_insert(value);
    }
    output
}

/// Execute one allow-listed fetch and return the frontend-facing shape.
pub async fn net_fetch(
    manager: &PluginManager,
    plugin_id: &str,
    request: &ExtensionNetRequest,
) -> Result<Value, String> {
    let record = require_plugin(manager.db(), plugin_id)?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    require_permission(&record)?;
    if record.net_allow_hosts.is_empty() {
        return Err("Plugin does not declare any net.allowHosts".to_string());
    }

    let mut current_url = Url::parse(request.url.trim())
        .map_err(|error| format!("Invalid URL: {error}"))?;
    let initial_host = validate_fetch_url(&current_url, &record.net_allow_hosts)?;
    let mut method = parse_method(request.method.as_deref())?;
    let mut headers = forwardable_headers(&request.headers);
    let mut body = request_body(request)?;
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    let timeout = Duration::from_millis(timeout_ms);

    let proxy_url = manager.proxy_url().await?;
    let mut direct = is_local_host(&initial_host);
    let mut client = build_client(&proxy_url, direct, timeout)?;

    let mut redirects = 0usize;
    let response = loop {
        let request_builder = client
            .request(method.clone(), current_url.clone())
            .headers(headers.clone());
        let request_builder = match &body {
            Some(bytes) => request_builder.body(bytes.clone()),
            None => request_builder,
        };
        let response = request_builder
            .send()
            .await
            .map_err(|error| format!("Failed to fetch '{}': {error}", current_url))?;

        if !response.status().is_redirection() {
            break response;
        }
        let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
            break response;
        };
        let location = location
            .to_str()
            .map_err(|_| "The redirect Location header is not valid UTF-8".to_string())?;
        if redirects >= MAX_REDIRECTS {
            return Err(format!("Too many redirects (at most {MAX_REDIRECTS})"));
        }
        let next_url = current_url
            .join(location)
            .map_err(|error| format!("Invalid redirect target: {error}"))?;
        let next_host = validate_fetch_url(&next_url, &record.net_allow_hosts)?;
        redirects += 1;

        let status = response.status().as_u16();
        if status == 303
            || ((status == 301 || status == 302)
                && method != Method::GET
                && method != Method::HEAD)
        {
            method = Method::GET;
            body = None;
            headers.remove(reqwest::header::CONTENT_TYPE);
            headers.remove(reqwest::header::CONTENT_ENCODING);
        }

        let next_direct = is_local_host(&next_host);
        if next_direct != direct {
            direct = next_direct;
            client = build_client(&proxy_url, direct, timeout)?;
        }
        current_url = next_url;
    };

    let status = response.status();
    let final_url = response.url().to_string();
    let headers = response_headers(response.headers());
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    if let Some(length) = response.content_length() {
        if length > MAX_BODY_BYTES as u64 {
            return Err("The response body exceeds 10 MB".to_string());
        }
    }

    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read the response body: {error}"))?
    {
        if bytes.len() + chunk.len() > MAX_BODY_BYTES {
            return Err("The response body exceeds 10 MB".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }

    let binary = response_is_binary(content_type.as_deref(), request.response_type.as_deref());
    let mut payload = json!({
        "status": status.as_u16(),
        "statusText": status.canonical_reason().unwrap_or_default(),
        "ok": status.is_success(),
        "url": final_url,
        "headers": headers,
        "isBinary": binary,
    });
    if binary {
        payload["bodyBase64"] = Value::String(BASE64.encode(&bytes));
    } else {
        payload["bodyText"] = Value::String(String::from_utf8_lossy(&bytes).into_owned());
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::PluginKind;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_manager() -> (tempfile::TempDir, super::super::PluginManagerState) {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, dir.path().join("appdata"));
        (dir, manager)
    }

    fn install_net_plugin(
        manager: &PluginManager,
        permissions: &[&str],
        allow_hosts: &[&str],
        enabled: bool,
    ) {
        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "net-demo".to_string(),
                package_name: "net-demo".to_string(),
                display_name: "Net Demo".to_string(),
                kind: PluginKind::Extension,
                enabled,
                source_type: "local".to_string(),
                permissions: permissions.iter().map(|value| value.to_string()).collect(),
                net_allow_hosts: allow_hosts.iter().map(|value| value.to_string()).collect(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    async fn spawn_server(response: &'static str) -> std::net::SocketAddr {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        address
    }

    fn request(url: String) -> ExtensionNetRequest {
        ExtensionNetRequest {
            url,
            ..ExtensionNetRequest::default()
        }
    }

    #[test]
    fn allow_list_matching_is_exact_for_plain_hosts_and_strict_for_wildcards() {
        let hosts = vec![
            "api.example.com".to_string(),
            "*.widgets.example.com".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        assert!(host_matches_allow_list(&hosts, "API.example.com"));
        assert!(host_matches_allow_list(&hosts, "a.widgets.example.com"));
        assert!(host_matches_allow_list(&hosts, "deep.a.widgets.example.com"));
        assert!(host_matches_allow_list(&hosts, "127.0.0.1"));
        assert!(host_matches_allow_list(&hosts, "[::1]"));
        // The wildcard never matches its bare parent domain.
        assert!(!host_matches_allow_list(&hosts, "widgets.example.com"));
        assert!(!host_matches_allow_list(&hosts, "example.com"));
        assert!(!host_matches_allow_list(&hosts, "evil-api.example.com"));
        assert!(!host_matches_allow_list(&hosts, ""));
        assert!(!host_matches_allow_list(&[], "127.0.0.1"));
    }

    #[test]
    fn urls_are_limited_to_http_and_https_and_declared_hosts() {
        let hosts = vec!["api.example.com".to_string()];
        assert!(validate_fetch_url(
            &Url::parse("https://api.example.com/v1").unwrap(),
            &hosts
        )
        .is_ok());
        assert!(validate_fetch_url(
            &Url::parse("http://api.example.com/v1").unwrap(),
            &hosts
        )
        .is_ok());
        assert!(validate_fetch_url(
            &Url::parse("file:///etc/passwd").unwrap(),
            &hosts
        )
        .is_err());
        assert!(validate_fetch_url(
            &Url::parse("https://other.example.com/v1").unwrap(),
            &hosts
        )
        .is_err());
        assert!(validate_fetch_url(&Url::parse("https://api.example.com.evil/").unwrap(), &hosts)
            .is_err());
    }

    #[test]
    fn forbidden_transport_headers_are_dropped_and_methods_are_limited() {
        let mut headers = BTreeMap::new();
        headers.insert("Host".to_string(), "evil.example".to_string());
        headers.insert("Content-Length".to_string(), "999".to_string());
        headers.insert("Transfer-Encoding".to_string(), "chunked".to_string());
        headers.insert("Authorization".to_string(), "Bearer demo".to_string());
        headers.insert("X-Custom".to_string(), "kept".to_string());
        let map = forwardable_headers(&headers);
        assert!(!map.contains_key("host"));
        assert!(!map.contains_key("content-length"));
        assert!(!map.contains_key("transfer-encoding"));
        assert_eq!(
            map.get("authorization").unwrap().to_str().unwrap(),
            "Bearer demo"
        );
        assert_eq!(map.get("x-custom").unwrap().to_str().unwrap(), "kept");

        for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"] {
            assert!(parse_method(Some(method)).is_ok(), "{method}");
        }
        assert!(parse_method(Some("TRACE")).is_err());
        assert!(parse_method(Some("CONNECT")).is_err());
        assert_eq!(parse_method(None).unwrap(), Method::GET);
    }

    #[test]
    fn request_bodies_are_size_checked_and_mutually_exclusive() {
        let mut request = ExtensionNetRequest::default();
        request.body_text = Some("hello".to_string());
        request.body_base64 = Some("aGVsbG8=".to_string());
        assert!(request_body(&request).is_err());

        let request = ExtensionNetRequest {
            body_base64: Some(BASE64.encode(b"hello")),
            ..ExtensionNetRequest::default()
        };
        assert_eq!(request_body(&request).unwrap().unwrap(), b"hello");
    }

    #[tokio::test]
    async fn fetches_from_an_allow_listed_loopback_host() {
        let (_dir, manager) = test_manager();
        install_net_plugin(&manager, &["net:fetch"], &["127.0.0.1"], true);
        let address = spawn_server(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        )
        .await;

        let result = net_fetch(
            &manager,
            "net-demo",
            &request(format!("http://{address}/ok")),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], json!(200));
        assert_eq!(result["ok"], true);
        assert_eq!(result["bodyText"], "hello");
        assert_eq!(result["isBinary"], false);
    }

    #[tokio::test]
    async fn refuses_undeclared_hosts_disabled_plugins_and_missing_permissions() {
        let (_dir, manager) = test_manager();
        install_net_plugin(&manager, &["net:fetch"], &["127.0.0.1"], true);

        let error = net_fetch(
            &manager,
            "net-demo",
            &request("http://localhost:1/".to_string()),
        )
        .await
        .unwrap_err();
        assert!(error.contains("not in this plugin"), "{error}");

        let error = net_fetch(
            &manager,
            "net-demo",
            &request("ftp://127.0.0.1/file".to_string()),
        )
        .await
        .unwrap_err();
        assert!(error.contains("http and https"), "{error}");

        install_net_plugin(&manager, &[], &["127.0.0.1"], true);
        let error = net_fetch(&manager, "net-demo", &request("http://127.0.0.1:1/".to_string()))
            .await
            .unwrap_err();
        assert!(error.contains("net:fetch"), "{error}");

        install_net_plugin(&manager, &["net:fetch"], &[], true);
        let error = net_fetch(&manager, "net-demo", &request("http://127.0.0.1:1/".to_string()))
            .await
            .unwrap_err();
        assert!(error.contains("net.allowHosts"), "{error}");

        install_net_plugin(&manager, &["net:fetch"], &["127.0.0.1"], false);
        let error = net_fetch(&manager, "net-demo", &request("http://127.0.0.1:1/".to_string()))
            .await
            .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn redirects_are_revalidated_against_the_allow_list() {
        let (_dir, manager) = test_manager();
        install_net_plugin(&manager, &["net:fetch"], &["127.0.0.1"], true);
        let address = spawn_server(
            "HTTP/1.1 302 Found\r\nLocation: http://evil.example/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;

        let error = net_fetch(
            &manager,
            "net-demo",
            &request(format!("http://{address}/redirect")),
        )
        .await
        .unwrap_err();
        assert!(error.contains("evil.example"), "{error}");
        assert!(error.contains("net.allowHosts"), "{error}");
    }

    #[tokio::test]
    async fn binary_responses_are_base64_encoded() {
        let (_dir, manager) = test_manager();
        install_net_plugin(&manager, &["net:fetch"], &["127.0.0.1"], true);
        let address = spawn_server(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: close\r\n\r\n\x01\x02\x03",
        )
        .await;

        let result = net_fetch(
            &manager,
            "net-demo",
            &request(format!("http://{address}/bin")),
        )
        .await
        .unwrap();
        assert_eq!(result["isBinary"], true);
        assert_eq!(result["bodyBase64"], BASE64.encode([1u8, 2, 3]));
        assert!(result.get("bodyText").is_none());
    }

    #[test]
    fn extension_net_proxy_urls_upgrade_socks5_to_remote_dns() {
        assert_eq!(
            normalize_net_proxy_url("socks5://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_net_proxy_url("  SOCKS5://user:pass@proxy.example.com:1080  "),
            "socks5h://user:pass@proxy.example.com:1080"
        );
        assert_eq!(
            normalize_net_proxy_url("socks5h://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_net_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
    }
}
