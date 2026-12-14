//! Trusted reverse-proxy allowlist and real client IP / HTTPS resolution.
//!
//! By default no forwarding header is trusted: the direct TCP peer is the
//! client address. Only when `AI_TOOLBOX_TRUSTED_PROXIES` contains the peer IP
//! do we peel `X-Forwarded-For` from right to left and honor
//! `X-Forwarded-Proto: https` for cookie `Secure` flags.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use http::HeaderMap;

/// Normalize IPv4-mapped IPv6 addresses (for example `::ffff:127.0.0.1`) to
/// plain IPv4 and leave every other address unchanged.
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl Cidr {
    fn v4(address: Ipv4Addr, prefix: u8) -> Option<Self> {
        if prefix > 32 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Some(Self::V4 {
            network: u32::from(address) & mask,
            mask,
        })
    }

    fn v6(address: Ipv6Addr, prefix: u8) -> Option<Self> {
        if prefix > 128 {
            return None;
        }
        if let Some(v4) = address.to_ipv4_mapped() {
            if prefix >= 96 {
                return Self::v4(v4, prefix - 96);
            }
        }
        let mask = if prefix == 0 {
            0
        } else {
            u128::MAX << (128 - prefix)
        };
        Some(Self::V6 {
            network: u128::from(address) & mask,
            mask,
        })
    }

    fn parse(token: &str) -> Option<Self> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        if let Some((ip_part, prefix_part)) = token.split_once('/') {
            let prefix_text = prefix_part.trim();
            if prefix_text.is_empty() || !prefix_text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let prefix = prefix_text.parse::<u8>().ok()?;
            let ip = ip_part.trim().parse::<IpAddr>().ok()?;
            return match ip {
                IpAddr::V4(v4) => Self::v4(v4, prefix),
                IpAddr::V6(v6) => Self::v6(v6, prefix),
            };
        }
        let ip = token.parse::<IpAddr>().ok()?;
        match normalize_ip(ip) {
            IpAddr::V4(v4) => Self::v4(v4, 32),
            IpAddr::V6(v6) => Self::v6(v6, 128),
        }
    }

    fn contains(self, ip: IpAddr) -> bool {
        match (self, normalize_ip(ip)) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == network,
            _ => false,
        }
    }
}

/// Parsed trusted reverse-proxy CIDR set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies {
    cidrs: Vec<Cidr>,
}

impl TrustedProxies {
    /// Parse comma, semicolon or whitespace separated IP / CIDR entries.
    /// Invalid entries are returned separately so callers can log them.
    pub fn parse(raw: &str) -> (Self, Vec<String>) {
        let mut cidrs = Vec::new();
        let mut invalid = Vec::new();
        for token in raw.split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace()) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            match Cidr::parse(trimmed) {
                Some(cidr) => cidrs.push(cidr),
                None => invalid.push(trimmed.to_string()),
            }
        }
        (Self { cidrs }, invalid)
    }

    pub fn is_empty(&self) -> bool {
        self.cidrs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cidrs.len()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let normalized = normalize_ip(ip);
        self.cidrs.iter().any(|cidr| cidr.contains(normalized))
    }

    /// Whether the direct TCP peer is a trusted proxy hop.
    pub fn trusts_peer(&self, peer: IpAddr) -> bool {
        !self.is_empty() && self.contains(peer)
    }

    /// Resolve the real client IP for a request from `peer` and its headers.
    pub fn resolve_client_ip(&self, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
        let peer_ip = normalize_ip(peer.ip());
        if !self.trusts_peer(peer_ip) {
            return peer_ip;
        }
        extract_xff(headers, self).unwrap_or(peer_ip)
    }

    /// Whether the original client connection used HTTPS. A direct absolute
    /// `https` URI scheme always counts; otherwise `X-Forwarded-Proto: https`
    /// is honored only from a trusted proxy peer.
    pub fn request_is_https(
        &self,
        scheme: Option<&str>,
        peer: SocketAddr,
        headers: &HeaderMap,
    ) -> bool {
        if scheme.is_some_and(|value| value.eq_ignore_ascii_case("https")) {
            return true;
        }
        if !self.trusts_peer(peer.ip()) {
            return false;
        }
        headers
            .get_all("x-forwarded-proto")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.rsplit(','))
            .map(str::trim)
            .find(|value| !value.is_empty())
            .is_some_and(|value| value.eq_ignore_ascii_case("https"))
    }
}

fn extract_xff(headers: &HeaderMap, trusted: &TrustedProxies) -> Option<IpAddr> {
    let mut last_trusted: Option<IpAddr> = None;
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        let Ok(raw) = value.to_str() else {
            return last_trusted;
        };
        for part in raw.rsplit(',') {
            let Some(ip) = parse_forwarded_ip(part) else {
                return last_trusted;
            };
            if !trusted.contains(ip) {
                return Some(ip);
            }
            last_trusted = Some(ip);
        }
    }
    last_trusted
}

fn parse_forwarded_ip(raw: &str) -> Option<IpAddr> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some(normalize_ip(ip));
    }
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return Some(normalize_ip(addr.ip()));
    }
    if let Some(inner) = text.strip_prefix('[').and_then(|value| value.strip_suffix(']')) {
        if let Ok(ip) = inner.parse::<IpAddr>() {
            return Some(normalize_ip(ip));
        }
    }
    None
}
