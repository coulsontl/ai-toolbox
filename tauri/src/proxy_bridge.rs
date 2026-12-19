//! Lightweight local HTTP -> SOCKS5 bridge.
//!
//! Bun's `fetch` only understands HTTP(S) proxies, so a SOCKS5 proxy selected
//! for a plugin channel or plugin account is exposed through a loopback HTTP
//! proxy that tunnels every request through the configured SOCKS5 server.
//! Bridges are started lazily on first use and cached per normalized SOCKS5
//! endpoint for the lifetime of the process.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const HTTP_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const SOCKS5_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Socks5Endpoint {
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
}

impl Socks5Endpoint {
    fn cache_key(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let mut url = String::from("socks5://");
        if let Some(username) = self.username.as_deref() {
            url.push_str(&percent_encode_userinfo(username));
            if let Some(password) = self.password.as_deref() {
                url.push(':');
                url.push_str(&percent_encode_userinfo(password));
            }
            url.push('@');
        }
        url.push_str(&host);
        url.push(':');
        url.push_str(&self.port.to_string());
        url
    }
}

fn bridge_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return a loopback HTTP proxy URL that tunnels every request through the
/// given SOCKS5 proxy, starting the bridge on first use.
pub async fn ensure_http_bridge_for_socks5(socks5_url: &str) -> Result<String, String> {
    let endpoint = parse_socks5_endpoint(socks5_url)?;
    let cache_key = endpoint.cache_key();
    let mut cache = bridge_cache().lock().await;
    if let Some(existing) = cache.get(&cache_key) {
        return Ok(existing.clone());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| format!("Failed to bind the local SOCKS5 HTTP bridge: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("Failed to read the local SOCKS5 HTTP bridge address: {error}"))?
        .port();
    let bridge_url = format!("http://127.0.0.1:{port}");
    let accept_endpoint = endpoint.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let endpoint = accept_endpoint.clone();
                    tokio::spawn(async move {
                        if let Err(error) = handle_http_bridge_connection(stream, endpoint).await {
                            log::debug!("local SOCKS5 HTTP bridge connection ended: {error}");
                        }
                    });
                }
                Err(error) => {
                    log::warn!("local SOCKS5 HTTP bridge accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    });
    cache.insert(cache_key, bridge_url.clone());
    Ok(bridge_url)
}

fn parse_socks5_endpoint(raw_url: &str) -> Result<Socks5Endpoint, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("SOCKS5 proxy URL is empty".to_string());
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("socks5://{trimmed}")
    };
    let parsed = url::Url::parse(&normalized)
        .map_err(|error| format!("Invalid SOCKS5 proxy URL: {error}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "socks5" && scheme != "socks5h" {
        return Err(format!(
            "Unsupported proxy scheme '{scheme}': expected socks5:// or socks5h://"
        ));
    }
    let host = parsed
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "SOCKS5 proxy URL is missing a host".to_string())?
        .to_string();
    let port = parsed.port().unwrap_or(1080);
    if port == 0 {
        return Err("SOCKS5 proxy URL has an invalid port".to_string());
    }
    let username = {
        let raw = percent_decode(parsed.username());
        (!raw.is_empty()).then_some(raw)
    };
    let password = if username.is_some() {
        parsed.password().map(percent_decode)
    } else {
        None
    };
    Ok(Socks5Endpoint {
        host,
        port,
        username,
        password,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn percent_encode_userinfo(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(*byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{:02X}", byte));
        }
    }
    encoded
}

fn build_bad_gateway_response(diagnostic: &str) -> Vec<u8> {
    let sanitized: String = diagnostic
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(200)
        .collect();
    let detail = sanitized.trim();
    let body = if detail.is_empty() {
        "Bad Gateway".to_string()
    } else {
        format!("Bad Gateway: {detail}")
    };
    format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes()
}

async fn respond_bad_gateway(client: &mut TcpStream, diagnostic: &str) {
    let _ = client
        .write_all(&build_bad_gateway_response(diagnostic))
        .await;
}

async fn handle_http_bridge_connection(
    mut client: TcpStream,
    endpoint: Socks5Endpoint,
) -> Result<(), String> {
    let (head_bytes, leftover) = read_http_head(&mut client).await?;
    let head = parse_http_head(&head_bytes)?;

    if head.method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_connect_authority(&head.target)?;
        let mut upstream = match connect_via_socks5(&endpoint, &host, port).await {
            Ok(stream) => stream,
            Err(error) => {
                respond_bad_gateway(&mut client, &error).await;
                return Err(error);
            }
        };
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|error| format!("Failed to acknowledge CONNECT: {error}"))?;
        if !leftover.is_empty() {
            upstream
                .write_all(&leftover)
                .await
                .map_err(|error| format!("Failed to forward buffered CONNECT bytes: {error}"))?;
        }
        tokio::io::copy_bidirectional(&mut client, &mut upstream)
            .await
            .map_err(|error| format!("CONNECT tunnel closed: {error}"))?;
        return Ok(());
    }

    let target = url::Url::parse(&head.target)
        .map_err(|error| format!("Invalid proxy request target: {error}"))?;
    if target.scheme() != "http" {
        let error = format!(
            "Unsupported absolute-form proxy target scheme '{}'",
            target.scheme()
        );
        respond_bad_gateway(&mut client, &error).await;
        return Err(error);
    }
    let host = target
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .map(str::to_string)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "Proxy request target is missing a host".to_string())?;
    let port = target.port_or_known_default().unwrap_or(80);
    let origin_form = {
        let mut path = target.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(query) = target.query() {
            path.push('?');
            path.push_str(query);
        }
        path
    };
    let mut upstream = match connect_via_socks5(&endpoint, &host, port).await {
        Ok(stream) => stream,
        Err(error) => {
            respond_bad_gateway(&mut client, &error).await;
            return Err(error);
        }
    };
    let mut forwarded_head = format!(
        "{} {} {}\r\n",
        head.method, origin_form, head.version
    );
    for (name, value) in &head.headers {
        let lowered = name.to_ascii_lowercase();
        if matches!(
            lowered.as_str(),
            "connection" | "keep-alive" | "proxy-connection" | "proxy-authorization"
        ) {
            continue;
        }
        forwarded_head.push_str(name);
        forwarded_head.push_str(": ");
        forwarded_head.push_str(value);
        forwarded_head.push_str("\r\n");
    }
    // Force a single-request connection so upstream cannot keep-alive across
    // requests on a tunnel that only rewrote the first absolute-form target.
    forwarded_head.push_str("Connection: close\r\n\r\n");
    upstream
        .write_all(forwarded_head.as_bytes())
        .await
        .map_err(|error| format!("Failed to forward HTTP request head: {error}"))?;
    if !leftover.is_empty() {
        upstream
            .write_all(&leftover)
            .await
            .map_err(|error| format!("Failed to forward buffered request body bytes: {error}"))?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream)
        .await
        .map_err(|error| format!("Plain HTTP proxy tunnel closed: {error}"))?;
    Ok(())
}

struct HttpRequestHead {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

async fn read_http_head(stream: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut buffer: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + HTTP_HEADER_TIMEOUT;
    loop {
        if let Some(end) = find_header_end(&buffer) {
            if end > MAX_HTTP_HEADER_BYTES {
                return Err("HTTP request header exceeds 32 KiB".to_string());
            }
            let leftover = buffer.split_off(end);
            return Ok((buffer, leftover));
        }
        if buffer.len() > MAX_HTTP_HEADER_BYTES {
            return Err("HTTP request header exceeds 32 KiB".to_string());
        }
        let read = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| "Timed out reading the HTTP request header".to_string())?
            .map_err(|error| format!("Failed to read the HTTP request header: {error}"))?;
        if read == 0 {
            return Err("Connection closed before the HTTP request header completed".to_string());
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn parse_http_head(bytes: &[u8]) -> Result<HttpRequestHead, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.split("\r\n");
    let request_line = lines
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| "HTTP proxy request is missing a request line".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "HTTP proxy request is missing a method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "HTTP proxy request is missing a target".to_string())?
        .to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok(HttpRequestHead {
        method,
        target,
        version,
        headers,
    })
}

fn parse_connect_authority(authority: &str) -> Result<(String, u16), String> {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return Err("CONNECT target is empty".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("Invalid CONNECT target '{trimmed}'"))?;
        let host = rest[..end].to_string();
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            443
        } else if let Some(port) = after.strip_prefix(':') {
            port.parse::<u16>()
                .map_err(|_| format!("Invalid CONNECT port in '{trimmed}'"))?
        } else {
            return Err(format!("Invalid CONNECT target '{trimmed}'"));
        };
        return Ok((host, port));
    }
    match trimmed.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| format!("Invalid CONNECT port in '{trimmed}'"))?;
            Ok((host.to_string(), port))
        }
        _ => Ok((trimmed.to_string(), 443)),
    }
}

async fn connect_via_socks5(
    endpoint: &Socks5Endpoint,
    destination_host: &str,
    destination_port: u16,
) -> Result<TcpStream, String> {
    connect_via_socks5_with_timeout(
        endpoint,
        destination_host,
        destination_port,
        SOCKS5_CONNECT_TIMEOUT,
    )
    .await
}

async fn connect_via_socks5_with_timeout(
    endpoint: &Socks5Endpoint,
    destination_host: &str,
    destination_port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    tokio::time::timeout(timeout, async {
        let mut stream = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
            .await
            .map_err(|error| format!("Failed to connect to the SOCKS5 proxy: {error}"))?;
        perform_socks5_handshake(&mut stream, endpoint, destination_host, destination_port)
            .await?;
        Ok::<TcpStream, String>(stream)
    })
    .await
    .map_err(|_| "Timed out connecting to or handshaking with the SOCKS5 proxy".to_string())?
}

async fn perform_socks5_handshake(
    stream: &mut TcpStream,
    endpoint: &Socks5Endpoint,
    destination_host: &str,
    destination_port: u16,
) -> Result<(), String> {
    let has_credentials = endpoint.username.is_some();
    let methods: Vec<u8> = if has_credentials {
        vec![0x00, 0x02]
    } else {
        vec![0x00]
    };
    let mut greeting = Vec::with_capacity(2 + methods.len());
    greeting.push(0x05);
    greeting.push(methods.len() as u8);
    greeting.extend_from_slice(&methods);
    stream
        .write_all(&greeting)
        .await
        .map_err(|error| format!("Failed to send the SOCKS5 greeting: {error}"))?;

    let mut method_reply = [0u8; 2];
    stream
        .read_exact(&mut method_reply)
        .await
        .map_err(|error| format!("Failed to read the SOCKS5 method reply: {error}"))?;
    if method_reply[0] != 0x05 {
        return Err(format!(
            "SOCKS5 proxy answered with unsupported version {}",
            method_reply[0]
        ));
    }
    match method_reply[1] {
        0x00 => {}
        0x02 => {
            let username = endpoint
                .username
                .as_deref()
                .ok_or_else(|| "SOCKS5 proxy requested username/password auth".to_string())?;
            let password = endpoint.password.as_deref().unwrap_or("");
            let username_bytes = username.as_bytes();
            let password_bytes = password.as_bytes();
            if username_bytes.len() > 255 || password_bytes.len() > 255 {
                return Err("SOCKS5 username or password exceeds 255 bytes".to_string());
            }
            let mut auth = Vec::with_capacity(3 + username_bytes.len() + password_bytes.len());
            auth.push(0x01);
            auth.push(username_bytes.len() as u8);
            auth.extend_from_slice(username_bytes);
            auth.push(password_bytes.len() as u8);
            auth.extend_from_slice(password_bytes);
            stream
                .write_all(&auth)
                .await
                .map_err(|error| format!("Failed to send SOCKS5 credentials: {error}"))?;
            let mut auth_reply = [0u8; 2];
            stream
                .read_exact(&mut auth_reply)
                .await
                .map_err(|error| format!("Failed to read the SOCKS5 auth reply: {error}"))?;
            if auth_reply[0] != 0x01 || auth_reply[1] != 0x00 {
                return Err("SOCKS5 proxy rejected the supplied credentials".to_string());
            }
        }
        0xff => return Err("SOCKS5 proxy rejected all authentication methods".to_string()),
        other => return Err(format!("SOCKS5 proxy selected unsupported method {other}")),
    }

    let mut request = Vec::with_capacity(32);
    request.extend_from_slice(&[0x05, 0x01, 0x00]);
    let host_without_brackets = destination_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if let Ok(address) = host_without_brackets.parse::<Ipv4Addr>() {
        request.push(0x01);
        request.extend_from_slice(&address.octets());
    } else if let Ok(address) = host_without_brackets.parse::<Ipv6Addr>() {
        request.push(0x04);
        request.extend_from_slice(&address.octets());
    } else {
        let domain = host_without_brackets.as_bytes();
        if domain.is_empty() || domain.len() > 255 {
            return Err(format!(
                "Invalid SOCKS5 destination host '{destination_host}'"
            ));
        }
        request.push(0x03);
        request.push(domain.len() as u8);
        request.extend_from_slice(domain);
    }
    request.extend_from_slice(&destination_port.to_be_bytes());
    stream
        .write_all(&request)
        .await
        .map_err(|error| format!("Failed to send the SOCKS5 CONNECT request: {error}"))?;

    let mut reply_head = [0u8; 4];
    stream
        .read_exact(&mut reply_head)
        .await
        .map_err(|error| format!("Failed to read the SOCKS5 CONNECT reply: {error}"))?;
    if reply_head[0] != 0x05 {
        return Err(format!(
            "SOCKS5 proxy answered CONNECT with unsupported version {}",
            reply_head[0]
        ));
    }
    if reply_head[1] != 0x00 {
        return Err(format!(
            "SOCKS5 proxy refused CONNECT with reply code {:#04x}",
            reply_head[1]
        ));
    }
    match reply_head[3] {
        0x01 => {
            let mut skip = [0u8; 4 + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|error| format!("Failed to read the SOCKS5 bound IPv4: {error}"))?;
        }
        0x04 => {
            let mut skip = [0u8; 16 + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|error| format!("Failed to read the SOCKS5 bound IPv6: {error}"))?;
        }
        0x03 => {
            let mut length = [0u8; 1];
            stream
                .read_exact(&mut length)
                .await
                .map_err(|error| format!("Failed to read the SOCKS5 bound domain length: {error}"))?;
            let mut skip = vec![0u8; length[0] as usize + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|error| format!("Failed to read the SOCKS5 bound domain: {error}"))?;
        }
        other => {
            return Err(format!(
                "SOCKS5 proxy replied with unsupported address type {other}"
            ))
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::oneshot;

    async fn start_mock_socks5(
        expected_auth: Option<(String, String)>,
    ) -> (u16, oneshot::Receiver<(String, u16)>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = oneshot::channel();
        let seen_tx = Arc::new(std::sync::Mutex::new(Some(seen_tx)));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let expected_auth = expected_auth.clone();
                let seen_tx = seen_tx.clone();
                tokio::spawn(async move {
                    let mut greeting = [0u8; 2];
                    if stream.read_exact(&mut greeting).await.is_err() {
                        return;
                    }
                    let mut methods = vec![0u8; greeting[1] as usize];
                    if stream.read_exact(&mut methods).await.is_err() {
                        return;
                    }
                    let wants_auth = expected_auth.is_some();
                    let chosen = if wants_auth {
                        if !methods.contains(&0x02) {
                            let _ = stream.write_all(&[0x05, 0xff]).await;
                            return;
                        }
                        0x02
                    } else {
                        0x00
                    };
                    if stream.write_all(&[0x05, chosen]).await.is_err() {
                        return;
                    }
                    if chosen == 0x02 {
                        let mut header = [0u8; 2];
                        if stream.read_exact(&mut header).await.is_err() {
                            return;
                        }
                        let mut username = vec![0u8; header[1] as usize];
                        if stream.read_exact(&mut username).await.is_err() {
                            return;
                        }
                        let mut plen = [0u8; 1];
                        if stream.read_exact(&mut plen).await.is_err() {
                            return;
                        }
                        let mut password = vec![0u8; plen[0] as usize];
                        if stream.read_exact(&mut password).await.is_err() {
                            return;
                        }
                        let expected = expected_auth.clone().unwrap();
                        let ok = header[0] == 0x01
                            && username == expected.0.as_bytes()
                            && password == expected.1.as_bytes();
                        if stream
                            .write_all(&[0x01, if ok { 0x00 } else { 0x01 }])
                            .await
                            .is_err()
                            || !ok
                        {
                            return;
                        }
                    }
                    let mut request_head = [0u8; 4];
                    if stream.read_exact(&mut request_head).await.is_err() {
                        return;
                    }
                    if request_head[0] != 0x05 || request_head[1] != 0x01 {
                        return;
                    }
                    let host = match request_head[3] {
                        0x01 => {
                            let mut octets = [0u8; 4];
                            if stream.read_exact(&mut octets).await.is_err() {
                                return;
                            }
                            Ipv4Addr::from(octets).to_string()
                        }
                        0x04 => {
                            let mut octets = [0u8; 16];
                            if stream.read_exact(&mut octets).await.is_err() {
                                return;
                            }
                            Ipv6Addr::from(octets).to_string()
                        }
                        0x03 => {
                            let mut len = [0u8; 1];
                            if stream.read_exact(&mut len).await.is_err() {
                                return;
                            }
                            let mut domain = vec![0u8; len[0] as usize];
                            if stream.read_exact(&mut domain).await.is_err() {
                                return;
                            }
                            String::from_utf8_lossy(&domain).into_owned()
                        }
                        _ => return,
                    };
                    let mut port_bytes = [0u8; 2];
                    if stream.read_exact(&mut port_bytes).await.is_err() {
                        return;
                    }
                    let port = u16::from_be_bytes(port_bytes);
                    let mut target = match TcpStream::connect((host.as_str(), port)).await {
                        Ok(target) => target,
                        Err(_) => {
                            let _ = stream
                                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                                .await;
                            return;
                        }
                    };
                    if let Some(tx) = seen_tx.lock().unwrap().take() {
                        let _ = tx.send((host, port));
                    }
                    if stream
                        .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut target).await;
                });
            }
        });
        (port, seen_rx, handle)
    }

    async fn start_echo_server() -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = [0u8; 1024];
                    loop {
                        match stream.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => {
                                if stream.write_all(&buffer[..read]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });
        (port, handle)
    }

    fn bridge_port(bridge_url: &str) -> u16 {
        url::Url::parse(bridge_url)
            .unwrap()
            .port()
            .expect("bridge url has a port")
    }

    async fn run_connect_tunnel_test(
        socks_url: &str,
        destination_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let bridge_url = ensure_http_bridge_for_socks5(socks_url).await.unwrap();
        assert!(bridge_url.starts_with("http://127.0.0.1:"));
        let mut client = TcpStream::connect(("127.0.0.1", bridge_port(&bridge_url)))
            .await
            .unwrap();
        let connect = format!(
            "CONNECT 127.0.0.1:{destination_port} HTTP/1.1\r\nHost: 127.0.0.1:{destination_port}\r\n\r\n"
        );
        client.write_all(connect.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).await.unwrap();
            head.push(byte[0]);
        }
        assert!(
            String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
            "unexpected CONNECT reply: {}",
            String::from_utf8_lossy(&head)
        );
        client.write_all(payload).await.unwrap();
        let mut echoed = vec![0u8; payload.len()];
        client.read_exact(&mut echoed).await.unwrap();
        echoed
    }

    #[tokio::test]
    async fn connect_tunnel_without_authentication_round_trips() {
        let (socks_port, seen_rx, _socks_handle) = start_mock_socks5(None).await;
        let (echo_port, _echo_handle) = start_echo_server().await;
        let socks_url = format!("socks5://127.0.0.1:{socks_port}");
        let echoed = tokio::time::timeout(
            Duration::from_secs(10),
            run_connect_tunnel_test(&socks_url, echo_port, b"ping"),
        )
        .await
        .expect("CONNECT test timed out");
        assert_eq!(echoed, b"ping");
        let (host, port) = tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("socks target channel timed out")
            .expect("socks target was not recorded");
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, echo_port);
    }

    #[tokio::test]
    async fn connect_tunnel_with_username_password_auth_round_trips() {
        let (socks_port, seen_rx, _socks_handle) = start_mock_socks5(Some((
            "alice".to_string(),
            "p@ss:word!".to_string(),
        )))
        .await;
        let (echo_port, _echo_handle) = start_echo_server().await;
        let socks_url = format!(
            "socks5h://alice:p%40ss%3Aword%21@127.0.0.1:{socks_port}"
        );
        let echoed = tokio::time::timeout(
            Duration::from_secs(10),
            run_connect_tunnel_test(&socks_url, echo_port, b"secret"),
        )
        .await
        .expect("authenticated CONNECT test timed out");
        assert_eq!(echoed, b"secret");
        let (host, port) = tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("socks target channel timed out")
            .expect("socks target was not recorded");
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, echo_port);
    }

    #[tokio::test]
    async fn plaintext_http_proxy_request_is_rewritten_to_origin_form() {
        let (socks_port, seen_rx, _socks_handle) = start_mock_socks5(None).await;
        let target_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let (request_tx, request_rx) = oneshot::channel::<String>();
        let target_handle = tokio::spawn(async move {
            let (mut stream, _) = target_listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 512];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let _ = request_tx.send(String::from_utf8_lossy(&request).to_string());
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
                .await
                .unwrap();
        });

        let bridge_url =
            ensure_http_bridge_for_socks5(&format!("socks5://127.0.0.1:{socks_port}"))
                .await
                .unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", bridge_port(&bridge_url)))
            .await
            .unwrap();
        let request = format!(
            "GET http://127.0.0.1:{target_port}/path?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\nProxy-Connection: keep-alive\r\nProxy-Authorization: Basic dXNlcjpwYXNz\r\nConnection: keep-alive\r\nKeep-Alive: timeout=5\r\n\r\n"
        );
        client.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut response))
            .await
            .expect("reading the proxied response timed out")
            .unwrap();
        let response_text = String::from_utf8_lossy(&response);
        assert!(response_text.starts_with("HTTP/1.1 200 OK"), "{response_text}");
        assert!(response_text.ends_with("hello"), "{response_text}");

        let received = tokio::time::timeout(Duration::from_secs(5), request_rx)
            .await
            .expect("target request channel timed out")
            .unwrap();
        assert!(
            received.starts_with("GET /path?x=1 HTTP/1.1\r\n"),
            "unexpected forwarded request: {received}"
        );
        let lower = received.to_ascii_lowercase();
        assert!(!lower.contains("proxy-connection"));
        assert!(!lower.contains("proxy-authorization"));
        assert!(!lower.contains("keep-alive"));
        assert_eq!(lower.matches("connection:").count(), 1, "{received}");
        assert!(lower.contains("\r\nconnection: close\r\n"), "{received}");

        let (host, port) = tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("socks target channel timed out")
            .unwrap();
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, target_port);
        let _ = tokio::time::timeout(Duration::from_secs(5), target_handle).await;
    }

    #[test]
    fn socks5_endpoint_parsing_decodes_credentials_and_ipv6_hosts() {
        let endpoint =
            parse_socks5_endpoint("socks5://user%20name:p%40ss@[::1]:1080").unwrap();
        assert_eq!(endpoint.host, "::1");
        assert_eq!(endpoint.port, 1080);
        assert_eq!(endpoint.username.as_deref(), Some("user name"));
        assert_eq!(endpoint.password.as_deref(), Some("p@ss"));
        assert_eq!(
            endpoint.cache_key(),
            "socks5://user%20name:p%40ss@[::1]:1080"
        );
        assert!(parse_socks5_endpoint("http://127.0.0.1:8080").is_err());
    }

    #[test]
    fn connect_authority_accepts_ipv6_forms_and_rejects_malformed_suffix() {
        assert_eq!(
            parse_connect_authority("[::1]:8443").unwrap(),
            ("::1".to_string(), 8443)
        );
        assert_eq!(
            parse_connect_authority("[::1]").unwrap(),
            ("::1".to_string(), 443)
        );
        assert!(parse_connect_authority("[::1]foo").is_err());
        assert!(parse_connect_authority("[::1]:bad").is_err());
        assert!(parse_connect_authority("[::1]:").is_err());
    }

    #[tokio::test]
    async fn connect_via_socks5_times_out_when_proxy_accepts_tcp_but_never_replies() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_handle = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(stream);
        });
        let endpoint = Socks5Endpoint {
            host: "127.0.0.1".to_string(),
            port,
            username: None,
            password: None,
        };
        let started = tokio::time::Instant::now();
        let error = connect_via_socks5_with_timeout(
            &endpoint,
            "example.test",
            443,
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert!(error.contains("Timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
        accept_handle.abort();
    }

    #[test]
    fn bad_gateway_response_carries_sanitized_text_body() {
        let response =
            String::from_utf8(build_bad_gateway_response("proxy refused\r\nX-Injected: yes"))
                .unwrap();
        assert!(response.starts_with("HTTP/1.1 502 Bad Gateway\r\n"));
        assert!(response.contains("Content-Type: text/plain; charset=utf-8\r\n"));
        assert!(response.contains("Content-Length: "));
        assert!(response.contains("\r\nConnection: close\r\n\r\n"));
        assert!(
            response.ends_with("Bad Gateway: proxy refused  X-Injected: yes"),
            "{response}"
        );
        assert_eq!(response.matches("\r\n\r\n").count(), 1);
    }
}
