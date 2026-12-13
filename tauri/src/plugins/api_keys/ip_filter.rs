//! Pure-stdlib IP / CIDR parsing and matching for the plugin gateway allowlist.
//!
//! The gateway can listen on `0.0.0.0` so LAN clients reach the plugin API
//! key routes. Source-address filtering must therefore work without any
//! external crate: this module parses single addresses and CIDR networks,
//! canonicalizes them once, and answers `allows(ip)` in a few bit operations.
//!
//! An entry is either a single IP (`192.168.31.3`, `fe80::1`) or a network
//! (`192.168.31.0/24`, `fd00::/8`). IPv4-mapped IPv6 addresses
//! (`::ffff:192.168.31.3`) are always unwrapped first, so a rule written in
//! either form matches a peer reported in the other.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

/// One compiled allowlist rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IpRule {
    Exact(IpAddr),
    V4 { network: u32, prefix: u8 },
    V6 { network: u128, prefix: u8 },
}

impl IpRule {
    fn matches(self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::Exact(expected), ip) => expected == ip,
            (Self::V4 { network, prefix }, IpAddr::V4(ip)) => {
                u32::from(ip) & mask_v4(prefix) == network
            }
            (Self::V6 { network, prefix }, IpAddr::V6(ip)) => {
                u128::from(ip) & mask_v6(prefix) == network
            }
            _ => false,
        }
    }

    fn to_canonical_string(self) -> String {
        match self {
            Self::Exact(ip) => ip.to_string(),
            Self::V4 { network, prefix } => {
                format!("{}/{}", Ipv4Addr::from(network), prefix)
            }
            Self::V6 { network, prefix } => {
                format!("{}/{}", Ipv6Addr::from(network), prefix)
            }
        }
    }
}

fn mask_v4(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

fn mask_v6(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    }
}

/// Unwrap an IPv4-mapped IPv6 address (`::ffff:192.168.31.3`) into its IPv4
/// form. Every other address is returned unchanged.
pub fn unmap_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ipv6) => ipv6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(ipv6)),
        IpAddr::V4(ipv4) => IpAddr::V4(ipv4),
    }
}

/// Whether an address is a loopback address, including the IPv4-mapped form a
/// dual-stack listener may report for `127.0.0.1`.
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match unmap_ip(ip) {
        IpAddr::V4(ipv4) => ipv4.is_loopback(),
        IpAddr::V6(ipv6) => ipv6.is_loopback(),
    }
}

/// Parse one allowlist entry into its compiled form.
fn parse_rule(entry: &str) -> Result<IpRule, String> {
    let (address, prefix) = match entry.split_once('/') {
        Some((address, prefix)) => (address.trim(), Some(prefix.trim())),
        None => (entry, None),
    };
    let address = address.trim();
    if address.is_empty() {
        return Err("the address part is empty".to_string());
    }
    let parsed: IpAddr = address
        .parse()
        .map_err(|_| "expected an IP address or an IP/prefix CIDR".to_string())?;
    let Some(prefix) = prefix else {
        return Ok(IpRule::Exact(unmap_ip(parsed)));
    };
    if prefix.is_empty() {
        return Err("the prefix length is empty".to_string());
    }
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| "the prefix length must be an integer".to_string())?;
    match parsed {
        IpAddr::V4(ipv4) => {
            if prefix > 32 {
                return Err("IPv4 prefix must be 0-32".to_string());
            }
            let network = u32::from(ipv4) & mask_v4(prefix);
            Ok(IpRule::V4 { network, prefix })
        }
        IpAddr::V6(ipv6) => {
            if prefix > 128 {
                return Err("IPv6 prefix must be 0-128".to_string());
            }
            let Some(ipv4) = ipv6.to_ipv4_mapped() else {
                let network = u128::from(ipv6) & mask_v6(prefix);
                return Ok(IpRule::V6 { network, prefix });
            };
            // A mapped address is matched after unwrapping, so its network
            // must be representable as an IPv4 prefix.
            if prefix < 96 {
                return Err(
                    "an IPv4-mapped IPv6 address requires a /96 or longer prefix".to_string()
                );
            }
            let prefix = prefix - 96;
            let network = u32::from(ipv4) & mask_v4(prefix);
            Ok(IpRule::V4 { network, prefix })
        }
    }
}

/// Trim, drop empty entries, validate every remaining entry and de-duplicate
/// while keeping the first-seen order.
///
/// Each accepted entry is stored in its canonical form: single addresses are
/// unwrapped and networks are masked (`192.168.31.3/24` becomes
/// `192.168.31.0/24`), so two spellings of the same rule collapse into one.
pub fn normalize_and_validate_allowed_ips(entries: &[String]) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for raw in entries {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let rule = parse_rule(entry)
            .map_err(|error| format!("Invalid IP allowlist entry '{entry}': {error}"))?;
        let canonical = rule.to_canonical_string();
        if seen.insert(canonical.clone()) {
            normalized.push(canonical);
        }
    }
    Ok(normalized)
}

/// A compiled allowlist. An empty list allows every address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IpAllowlist {
    rules: Vec<IpRule>,
}

impl IpAllowlist {
    /// Compile stored rules. A malformed rule is an error: the caller must
    /// keep its previous snapshot instead of silently widening access.
    pub fn from_rules(rules: &[String]) -> Result<Self, String> {
        let mut compiled = Vec::with_capacity(rules.len());
        for raw in rules {
            let entry = raw.trim();
            if entry.is_empty() {
                continue;
            }
            let rule = parse_rule(entry)
                .map_err(|error| format!("Invalid IP allowlist entry '{entry}': {error}"))?;
            compiled.push(rule);
        }
        Ok(Self { rules: compiled })
    }

    /// Whether no rule is configured. An empty allowlist admits everyone.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether one source address is covered by this allowlist.
    pub fn allows(&self, ip: IpAddr) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        let ip = unmap_ip(ip);
        self.rules.iter().any(|rule| rule.matches(ip))
    }
}

/// Best-effort local IPv4 addresses, used to show LAN clients which host to
/// connect to. `UdpSocket::connect` sends no packet; it only asks the OS which
/// interface would reach the documentation address `192.0.2.1`.
///
/// Any failure is silent: this is a display hint, never a security decision.
pub fn detect_local_lan_ips() -> Vec<String> {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    if socket.connect("192.0.2.1:80").is_err() {
        return Vec::new();
    }
    let Ok(address) = socket.local_addr() else {
        return Vec::new();
    };
    match address.ip() {
        IpAddr::V4(ipv4) if !ipv4.is_loopback() && !ipv4.is_unspecified() => {
            vec![ipv4.to_string()]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(value: &str) -> IpAddr {
        value.parse().expect("test IP")
    }

    fn rules(entries: &[&str]) -> IpAllowlist {
        IpAllowlist::from_rules(
            &entries
                .iter()
                .map(|entry| entry.to_string())
                .collect::<Vec<_>>(),
        )
        .expect("valid rules")
    }

    #[test]
    fn single_ipv4_and_ipv6_addresses_match_exactly() {
        let allowlist = rules(&["192.168.31.3", "fe80::1"]);
        assert!(allowlist.allows(ip("192.168.31.3")));
        assert!(allowlist.allows(ip("fe80::1")));
        assert!(!allowlist.allows(ip("192.168.31.4")));
        assert!(!allowlist.allows(ip("fe80::2")));
    }

    #[test]
    fn cidr_networks_match_every_address_inside_the_prefix() {
        let allowlist = rules(&["192.168.31.0/24", "10.0.0.0/8", "100.64.0.0/10", "fd00::/8"]);
        assert!(allowlist.allows(ip("192.168.31.1")));
        assert!(allowlist.allows(ip("192.168.31.255")));
        assert!(!allowlist.allows(ip("192.168.32.1")));
        assert!(allowlist.allows(ip("10.255.255.255")));
        assert!(!allowlist.allows(ip("11.0.0.0")));
        assert!(allowlist.allows(ip("100.64.0.1")));
        assert!(allowlist.allows(ip("100.127.255.255")));
        assert!(!allowlist.allows(ip("100.128.0.0")));
        assert!(allowlist.allows(ip("fd12:3456::1")));
        assert!(!allowlist.allows(ip("fe80::1")));
    }

    #[test]
    fn prefix_zero_matches_the_whole_address_family_only() {
        let v4 = rules(&["0.0.0.0/0"]);
        assert!(v4.allows(ip("203.0.113.9")));
        assert!(!v4.allows(ip("::1")));

        let v6 = rules(&["::/0"]);
        assert!(v6.allows(ip("::1")));
        assert!(!v6.allows(ip("203.0.113.9")));
    }

    #[test]
    fn a_host_bits_network_is_masked_on_storage_and_still_matches() {
        let normalized = normalize_and_validate_allowed_ips(&[
            " 192.168.31.3/24 ".to_string(),
            "fe80::1".to_string(),
        ])
        .unwrap();
        assert_eq!(normalized, vec!["192.168.31.0/24", "fe80::1"]);
        assert!(rules(&["192.168.31.3/24"]).allows(ip("192.168.31.77")));
    }

    #[test]
    fn ipv4_mapped_ipv6_is_unwrapped_for_rules_and_peers() {
        assert_eq!(
            unmap_ip(ip("::ffff:192.168.31.3")),
            ip("192.168.31.3")
        );
        assert!(is_loopback_ip(ip("::ffff:127.0.0.1")));
        assert!(is_loopback_ip(ip("::1")));
        assert!(!is_loopback_ip(ip("::ffff:192.168.31.3")));

        let normalized =
            normalize_and_validate_allowed_ips(&["::ffff:192.168.31.3".to_string()]).unwrap();
        assert_eq!(normalized, vec!["192.168.31.3"]);

        let allowlist = rules(&["192.168.31.0/24"]);
        assert!(allowlist.allows(ip("::ffff:192.168.31.10")));
        let mapped_rule = rules(&["::ffff:192.168.31.0/120"]);
        assert!(mapped_rule.allows(ip("192.168.31.10")));
    }

    #[test]
    fn malformed_entries_are_rejected_with_the_offending_value() {
        for (entry, needle) in [
            ("not-an-ip", "not-an-ip"),
            ("192.168.31.0/33", "192.168.31.0/33"),
            ("192.168.31.0/", "192.168.31.0/"),
            ("192.168.31.0/abc", "192.168.31.0/abc"),
            ("192.168.31.0/24/8", "192.168.31.0/24/8"),
            ("fd00::/129", "fd00::/129"),
            ("::ffff:192.168.31.0/64", "::ffff:192.168.31.0/64"),
            ("/24", "/24"),
        ] {
            let error =
                normalize_and_validate_allowed_ips(&[entry.to_string()]).unwrap_err();
            assert!(error.contains(needle), "{entry}: {error}");
            assert!(
                IpAllowlist::from_rules(&[entry.to_string()]).is_err(),
                "{entry}"
            );
        }
    }

    #[test]
    fn empty_and_blank_entries_are_dropped_and_emptiness_allows_everything() {
        let normalized = normalize_and_validate_allowed_ips(&[
            String::new(),
            "   ".to_string(),
        ])
        .unwrap();
        assert!(normalized.is_empty());

        let allowlist = IpAllowlist::default();
        assert!(allowlist.is_empty());
        assert!(allowlist.allows(ip("203.0.113.9")));
        assert!(allowlist.allows(ip("fd00::1")));
    }

    #[test]
    fn normalization_keeps_first_seen_order_and_deduplicates() {
        let normalized = normalize_and_validate_allowed_ips(&[
            " 10.0.0.0/8 ".to_string(),
            "192.168.31.3".to_string(),
            "10.0.0.0/8".to_string(),
            "::ffff:192.168.31.3".to_string(),
            "fe80::1".to_string(),
            String::new(),
        ])
        .unwrap();
        assert_eq!(
            normalized,
            vec!["10.0.0.0/8", "192.168.31.3", "fe80::1"]
        );
    }

    #[test]
    fn detect_local_lan_ips_never_reports_loopback_or_unspecified() {
        for entry in detect_local_lan_ips() {
            let parsed = ip(&entry);
            let IpAddr::V4(ipv4) = parsed else {
                panic!("expected an IPv4 hint, got {entry}");
            };
            assert!(!ipv4.is_loopback());
            assert!(!ipv4.is_unspecified());
        }
    }
}
