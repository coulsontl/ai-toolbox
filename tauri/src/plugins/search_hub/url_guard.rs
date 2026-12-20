//! Public-URL guard for `web_fetch`.
//!
//! `web_fetch` hands URLs to plugin `read` hooks, so the gateway validates every
//! URL before any hook runs: only plain `http://` / `https://` URLs without
//! credentials are accepted, internal host names and non-public IP literals are
//! rejected, and `execute_fetch` additionally resolves non-literal hosts to
//! make sure every returned address is public.

use std::net::IpAddr;
use std::time::Duration;

/// Upper bound for the asynchronous DNS lookup performed by
/// [`crate::plugins::search_hub::SearchBackend::resolve_host`].
pub const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Host details needed for the asynchronous DNS check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchTarget {
    /// Normalized host without IPv6 brackets (`trim_end_matches('.')` +
    /// lowercase).
    pub host: String,
    /// Effective port (`port_or_known_default`, falling back to 80).
    pub port: u16,
    /// Whether `host` is already an IP literal (no DNS lookup needed).
    pub is_ip_literal: bool,
}

/// Normalize a host for comparison and DNS lookup: trim trailing dots and
/// lowercase ASCII letters.
pub fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// Reject loopback / private / link-local / CGNAT / documentation / multicast /
/// reserved IPv4 addresses and their IPv6 equivalents (including IPv4-mapped
/// and NAT64 forms).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ipv4(v4);
            }
            let segments = v6.segments();
            let nat64 = segments[0] == 0x0064
                && segments[1] == 0xff9b
                && segments[2] == 0
                && segments[3] == 0
                && segments[4] == 0
                && segments[5] == 0;
            let documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || nat64
                || documentation
                || (segments[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (segments[0] & 0xffc0) == 0xfe80) // fe80::/10 link local
        }
    }
}

fn is_public_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    let cgnat = octets[0] == 100 && (64..=127).contains(&octets[1]);
    let ietf_protocol = octets[0] == 192 && octets[1] == 0 && octets[2] == 0;
    let benchmarking = octets[0] == 198 && (18..=19).contains(&octets[1]);
    let reserved = octets[0] >= 240;
    !(v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_unspecified()
        || v4.is_documentation()
        || v4.is_multicast()
        || octets[0] == 0
        || cgnat
        || ietf_protocol
        || benchmarking
        || reserved)
}

fn is_internal_host(host: &str) -> bool {
    host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
}

/// Synchronously validate that `url` is a public `http://` / `https://` URL.
pub fn validate_fetch_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".to_string());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|error| format!("Invalid URL '{trimmed}': {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported URL '{trimmed}': only http:// and https:// URLs are allowed"
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "Unsupported URL '{trimmed}': URLs with embedded credentials are not allowed"
        ));
    }
    let host = parsed
        .host_str()
        .map(normalize_host)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| {
            format!("Unsupported URL '{trimmed}': only http:// and https:// URLs are allowed")
        })?;
    if is_internal_host(&host) {
        return Err(format!(
            "Blocked URL '{trimmed}': host '{host}' is a loopback or private address"
        ));
    }
    let ip_candidate = strip_ipv6_brackets(&host);
    if let Ok(ip) = ip_candidate.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(format!(
                "Blocked URL '{trimmed}': host '{ip_candidate}' is a loopback or private address"
            ));
        }
    }
    Ok(())
}

/// Extract the normalized host, effective port and IP-literal flag from an
/// already validated URL for the asynchronous DNS check.
pub fn fetch_url_target(url: &str) -> Result<FetchTarget, String> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|error| format!("Invalid URL '{trimmed}': {error}"))?;
    let raw_host = parsed
        .host_str()
        .map(normalize_host)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| format!("URL '{trimmed}' is missing a host"))?;
    let host = strip_ipv6_brackets(&raw_host).to_string();
    let is_ip_literal = host.parse::<IpAddr>().is_ok();
    let port = parsed.port_or_known_default().unwrap_or(80);
    Ok(FetchTarget {
        host,
        port,
        is_ip_literal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_non_public_and_internal_targets() {
        for url in [
            "",
            "   ",
            "not a url",
            "ftp://example.com/a",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pass@example.com/",
            "https://user@example.com/",
            "http://localhost/admin",
            "http://localhost./admin",
            "http://foo.localhost/",
            "http://printer.local/",
            "http://service.internal/",
            "http://router.home.arpa/",
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://0.0.0.0/",
            "http://0.1.2.3/",
            "http://255.255.255.255/",
            "http://192.0.2.1/",
            "http://224.0.0.1/",
            "http://100.64.0.1/",
            "http://100.127.255.254/",
            "http://192.0.0.1/",
            "http://198.18.0.1/",
            "http://198.19.255.255/",
            "http://240.0.0.1/",
            "http://[::1]/",
            "http://[::]/",
            "http://[ff02::1]/",
            "http://[fc00::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[febf::1]/",
            "http://[64:ff9b::127.0.0.1]/",
            "http://[2001:db8::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:10.0.0.1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[::ffff:100.64.0.1]/",
        ] {
            assert!(validate_fetch_url(url).is_err(), "{url:?} should be blocked");
        }
    }

    #[test]
    fn allows_public_ips_and_domains() {
        for url in [
            "https://example.com/",
            "https://www.example.com./path?q=1",
            "http://example.com:8080/path",
            "http://1.1.1.1/",
            "http://8.8.8.8/",
            "http://100.63.255.255/",
            "http://100.128.0.0/",
            "http://172.15.255.255/",
            "http://172.32.0.0/",
            "http://192.0.1.1/",
            "http://198.17.255.255/",
            "http://198.20.0.0/",
            "https://[2606:4700:4700::1111]/",
            "http://[::ffff:8.8.8.8]/",
        ] {
            assert!(validate_fetch_url(url).is_ok(), "{url:?} should be allowed");
        }
    }

    #[test]
    fn fetch_url_target_normalizes_host_and_resolves_default_ports() {
        let target = fetch_url_target("https://Example.COM.:8443/x").unwrap();
        assert_eq!(
            target,
            FetchTarget {
                host: "example.com".to_string(),
                port: 8443,
                is_ip_literal: false,
            }
        );
        let target = fetch_url_target("http://example.com/x").unwrap();
        assert_eq!((target.port, target.is_ip_literal), (80, false));
        let target = fetch_url_target("https://example.com/x").unwrap();
        assert_eq!((target.port, target.is_ip_literal), (443, false));
        let target = fetch_url_target("https://[2606:4700:4700::1111]:8443/").unwrap();
        assert_eq!(
            target,
            FetchTarget {
                host: "2606:4700:4700::1111".to_string(),
                port: 8443,
                is_ip_literal: true,
            }
        );
        let target = fetch_url_target("http://93.184.216.34/").unwrap();
        assert_eq!(
            target,
            FetchTarget {
                host: "93.184.216.34".to_string(),
                port: 80,
                is_ip_literal: true,
            }
        );
    }
}
