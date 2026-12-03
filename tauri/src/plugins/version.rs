//! Semver-ish version parsing and comparison.
//!
//! Shared by the plugin updater (is `latest` newer than the installed
//! version?) and the official dist fallback (which published version is the
//! newest?). Kept dependency-free on purpose: the rules are small, and a
//! strict parser is easier to reason about than a permissive one.

use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParsedVersion {
    pub(crate) core: [u64; 3],
    pub(crate) prerelease: Vec<PrereleasePart>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PrereleasePart {
    Numeric(u64),
    Alpha(String),
}

/// Strict semver-ish parser: optional `v`, 1–3 numeric core segments, optional
/// prerelease, ignored build metadata. Invalid input returns `None`; the
/// caller treats "invalid" as "not newer" rather than guessing.
pub(crate) fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    // Build metadata never affects precedence.
    let raw = raw.split('+').next().unwrap_or_default();
    let (core_text, prerelease_text) = match raw.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (raw, None),
    };

    let parts: Vec<&str> = core_text.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut core = [0u64; 3];
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        core[index] = part.parse().ok()?;
    }

    let prerelease = match prerelease_text {
        Some(text) => {
            if text.is_empty() {
                return None;
            }
            let mut identifiers = Vec::new();
            for part in text.split('.') {
                if part.is_empty() {
                    return None;
                }
                if part.bytes().all(|byte| byte.is_ascii_digit()) {
                    if part.len() > 1 && part.starts_with('0') {
                        return None;
                    }
                    identifiers.push(PrereleasePart::Numeric(part.parse().ok()?));
                } else {
                    if !part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    {
                        return None;
                    }
                    identifiers.push(PrereleasePart::Alpha(part.to_string()));
                }
            }
            identifiers
        }
        None => Vec::new(),
    };

    Some(ParsedVersion { core, prerelease })
}

fn compare_prerelease(left: &[PrereleasePart], right: &[PrereleasePart]) -> Ordering {
    match (left.is_empty(), right.is_empty()) {
        (true, true) => Ordering::Equal,
        // A release outranks any prerelease of the same core version.
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (left_part, right_part) in left.iter().zip(right) {
                let order = match (left_part, right_part) {
                    (PrereleasePart::Numeric(left), PrereleasePart::Numeric(right)) => {
                        left.cmp(right)
                    }
                    (PrereleasePart::Numeric(_), PrereleasePart::Alpha(_)) => Ordering::Less,
                    (PrereleasePart::Alpha(_), PrereleasePart::Numeric(_)) => Ordering::Greater,
                    (PrereleasePart::Alpha(left), PrereleasePart::Alpha(right)) => left.cmp(right),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            left.len().cmp(&right.len())
        }
    }
}

pub(crate) fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some(current) = parse_version(current) else {
        return false;
    };
    let Some(latest) = parse_version(latest) else {
        return false;
    };
    current
        .core
        .cmp(&latest.core)
        .then_with(|| compare_prerelease(&current.prerelease, &latest.prerelease))
        == Ordering::Less
}

/// Whether `raw` is a valid version carrying a prerelease suffix
/// (`1.2.3-beta.1`). Invalid input is not a prerelease.
pub(crate) fn is_prerelease(raw: &str) -> bool {
    parse_version(raw).is_some_and(|version| !version.prerelease.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_covers_prereleases_and_invalid_input() {
        assert!(is_newer_version("1.2.3", "1.2.4"));
        assert!(!is_newer_version("1.2.3", "1.2.3"));
        assert!(!is_newer_version("1.2.4", "1.2.3"));

        assert!(is_newer_version("1.0.0-alpha", "1.0.0-alpha.1"));
        assert!(is_newer_version("1.0.0-alpha.1", "1.0.0-beta"));
        assert!(is_newer_version("1.0.0-beta", "1.0.0-rc"));
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0-rc.1"));

        assert!(!is_newer_version("1.0.0+build", "1.0.0"));
        assert!(is_newer_version("1.0.0+build", "1.0.1+build"));
        assert!(is_newer_version("v1.2.3", "1.2.4"));
        assert!(is_newer_version("1.2", "1.2.1"));
        assert!(is_newer_version("1", "1.0.1"));

        assert!(!is_newer_version("", "1.0.0"));
        assert!(!is_newer_version("latest", "1.0.0"));
        assert!(!is_newer_version("1.0.0.0", "1.0.1"));
        assert!(!is_newer_version("01.2.3", "1.2.4"));
    }

    #[test]
    fn prerelease_detection_is_strict() {
        assert!(is_prerelease("1.0.0-beta.1"));
        assert!(is_prerelease("v2.0.0-rc.1+build"));
        assert!(!is_prerelease("1.0.0"));
        assert!(!is_prerelease("1.0.0+build"));
        assert!(!is_prerelease("latest"));
        assert!(!is_prerelease("1.0.0.0"));
    }
}
