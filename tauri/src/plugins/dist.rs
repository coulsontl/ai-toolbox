//! Official Magpie `dist` branch fallback.
//!
//! The community publishes packages npm does not carry. Their repository keeps
//! a `dist` branch with a manifest (`index.json`) and prebuilt tarballs. When
//! `bun add <package>` fails for a `@magpie-community/*` package, the installer
//! fetches the matching tarball from that fixed URL, verifies its sha512 and
//! installs the local file instead. The market and the updater use the same
//! index so a package that only exists on `dist` stays visible and updatable.
//!
//! The index and tarballs are cached under `<app_data>/plugins`:
//! `cache/magpie-dist-index.json` (wrapped with `fetched_at`, one hour TTL) and
//! `packages/.dist-tarballs/`. Neither URL is configurable: a user-controlled
//! source would turn this into arbitrary-code installation.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use super::paths::PluginPaths;
use super::version::{is_newer_version, is_prerelease, parse_version};

pub const DIST_INDEX_URL: &str =
    "https://raw.githubusercontent.com/magpie-community/plugins/dist/index.json";
pub const DIST_RAW_BASE: &str = "https://raw.githubusercontent.com/magpie-community/plugins/dist/";

/// How long a cached index stays usable without a network refresh.
pub const DIST_INDEX_TTL_SECS: i64 = 3600;
/// The published index already contains every version's manifest (and readme),
/// so it grows quickly. Keep enough headroom for the next several months.
pub const MAX_DIST_INDEX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_DIST_TARBALL_BYTES: usize = 64 * 1024 * 1024;
const DIST_HOST: &str = "raw.githubusercontent.com";

const DIST_INDEX_TIMEOUT_SECS: u64 = 30;
const DIST_TARBALL_TIMEOUT_SECS: u64 = 90;
const DIST_PACKAGE_PREFIX: &str = "@magpie-community/";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DistIndex {
    #[serde(default)]
    pub packages: HashMap<String, DistPackage>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DistPackage {
    #[serde(default)]
    pub versions: BTreeMap<String, DistVersion>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DistVersion {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub integrity: String,
}

#[derive(Serialize, Deserialize)]
struct DistIndexCache {
    fetched_at: i64,
    index: DistIndex,
}

impl DistIndex {
    /// The version the installer should use when none is requested: the
    /// highest stable release, or the highest prerelease when no stable
    /// version exists. Versions that do not parse are ignored entirely.
    pub fn latest_version(&self, package: &str) -> Option<String> {
        let package = self.packages.get(package)?;
        let mut latest_stable: Option<&str> = None;
        let mut latest_prerelease: Option<&str> = None;
        for version in package.versions.keys() {
            if parse_version(version).is_none() {
                continue;
            }
            let slot = if is_prerelease(version) {
                &mut latest_prerelease
            } else {
                &mut latest_stable
            };
            let replace = match *slot {
                None => true,
                Some(current) => is_newer_version(current, version),
            };
            if replace {
                *slot = Some(version.as_str());
            }
        }
        latest_stable.or(latest_prerelease).map(str::to_string)
    }

    /// Exact version entry, if the index publishes it.
    pub fn version(&self, package: &str, version: &str) -> Option<&DistVersion> {
        self.packages.get(package)?.versions.get(version)
    }
}

/// Only official community packages may fall back to the dist branch.
pub fn is_dist_package(package: &str) -> bool {
    package.starts_with(DIST_PACKAGE_PREFIX)
}

/// Resolve the requested spec against the index. `None`, an empty string and
/// `latest` all mean "the newest published version"; anything else must match
/// a published version exactly.
pub fn resolve_version(
    index: &DistIndex,
    package: &str,
    requested: Option<&str>,
) -> Result<(String, DistVersion), String> {
    let requested = requested.map(str::trim).filter(|value| !value.is_empty());
    let version = match requested {
        Some(version) if !version.eq_ignore_ascii_case("latest") => version.to_string(),
        _ => index.latest_version(package).ok_or_else(|| {
            format!("The official Magpie dist branch publishes no version for {package}")
        })?,
    };
    let entry = index.version(package, &version).ok_or_else(|| {
        format!("The official Magpie dist branch publishes no {package}@{version}")
    })?;
    Ok((version, entry.clone()))
}

#[derive(Clone, Debug)]
pub struct LoadedDistIndex {
    pub index: DistIndex,
    /// True when the network refresh failed and this is a cached copy. A
    /// stale index may not contain packages published since it was fetched,
    /// so callers must not treat a miss as "not published".
    pub stale: bool,
}

/// Load the dist index, preferring a fresh cache and falling back to a stale
/// cache when the network fails. Only a failure with no cache at all is an
/// error.
pub async fn load_index(client: &Client, paths: &PluginPaths) -> Result<LoadedDistIndex, String> {
    let cache_path = paths.dist_index_cache_path();
    let cached = read_index_cache(&cache_path);
    let now = Utc::now().timestamp();
    if let Some(cache) = &cached {
        if now.saturating_sub(cache.fetched_at) < DIST_INDEX_TTL_SECS {
            return Ok(LoadedDistIndex {
                index: cache.index.clone(),
                stale: false,
            });
        }
    }

    match fetch_index(client).await {
        Ok(index) => {
            if let Err(error) = write_index_cache(&cache_path, now, &index) {
                log::warn!("Failed to cache the Magpie dist index: {error}");
            }
            Ok(LoadedDistIndex {
                index,
                stale: false,
            })
        }
        Err(error) => match cached {
            Some(cache) => {
                log::warn!(
                    "Failed to refresh the Magpie dist index ({error}); using the cached copy"
                );
                Ok(LoadedDistIndex {
                    index: cache.index,
                    stale: true,
                })
            }
            None => Err(error),
        },
    }
}

async fn fetch_index(client: &Client) -> Result<DistIndex, String> {
    let mut response = client
        .get(DIST_INDEX_URL)
        .timeout(Duration::from_secs(DIST_INDEX_TIMEOUT_SECS))
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "ai-toolbox")
        .send()
        .await
        .map_err(|error| format!("Failed to fetch the Magpie dist index: {error}"))?;
    ensure_official_dist_response(&response)?;

    if !response.status().is_success() {
        return Err(format!(
            "The Magpie dist index returned HTTP {}",
            response.status()
        ));
    }
    if let Some(length) = response.content_length() {
        if length > MAX_DIST_INDEX_BYTES as u64 {
            return Err(format!(
                "The Magpie dist index is {length} bytes; the limit is {MAX_DIST_INDEX_BYTES}"
            ));
        }
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read the Magpie dist index: {error}"))?
    {
        if body.len() + chunk.len() > MAX_DIST_INDEX_BYTES {
            return Err(format!(
                "The Magpie dist index exceeded the {MAX_DIST_INDEX_BYTES}-byte limit"
            ));
        }
        body.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&body)
        .map_err(|error| format!("Invalid Magpie dist index JSON: {error}"))
}

fn read_index_cache(path: &Path) -> Option<DistIndexCache> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn write_index_cache(path: &Path, fetched_at: i64, index: &DistIndex) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err(format!("'{}' has no parent directory", path.display()));
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let bytes = serde_json::to_vec(&DistIndexCache {
        fetched_at,
        index: index.clone(),
    })
    .map_err(|error| format!("Failed to serialize the Magpie dist index cache: {error}"))?;
    let temporary = unique_temporary_path(path);
    fs::write(&temporary, &bytes)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Failed to replace '{}': {error}", path.display()))
}

/// Download one tarball into the workspace, or reuse the cached copy when its
/// sha512 still matches. The index-provided path is validated before use, and
/// nothing is installed unless the integrity check passes.
pub async fn ensure_tarball(
    client: &Client,
    paths: &PluginPaths,
    package: &str,
    version: &str,
    entry: &DistVersion,
) -> Result<PathBuf, String> {
    validate_dist_file(&entry.file)?;

    let directory = paths.dist_tarball_dir();
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Failed to create '{}': {error}", directory.display()))?;
    let file_name = dist_tarball_file_name(package, version);
    let target = directory.join(&file_name);

    if target.is_file() {
        if let Ok(bytes) = fs::read(&target) {
            if verify_integrity(&bytes, &entry.integrity).is_ok() {
                return Ok(target);
            }
        }
        log::warn!(
            "Cached dist tarball '{}' failed its integrity check; downloading it again",
            target.display()
        );
    }

    let url = format!("{DIST_RAW_BASE}{}", entry.file);
    let mut response = client
        .get(&url)
        .timeout(Duration::from_secs(DIST_TARBALL_TIMEOUT_SECS))
        .header(reqwest::header::USER_AGENT, "ai-toolbox")
        .send()
        .await
        .map_err(|error| format!("Failed to download {url}: {error}"))?;
    ensure_official_dist_response(&response)?;

    if !response.status().is_success() {
        return Err(format!(
            "Downloading {url} returned HTTP {}",
            response.status()
        ));
    }
    if let Some(length) = response.content_length() {
        if length > MAX_DIST_TARBALL_BYTES as u64 {
            return Err(format!(
                "The tarball at {url} is {length} bytes; the limit is {MAX_DIST_TARBALL_BYTES}"
            ));
        }
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read {url}: {error}"))?
    {
        if body.len() + chunk.len() > MAX_DIST_TARBALL_BYTES {
            return Err(format!(
                "The tarball at {url} exceeded the {MAX_DIST_TARBALL_BYTES}-byte limit"
            ));
        }
        body.extend_from_slice(&chunk);
    }

    let temporary = directory.join(temporary_tarball_name(&file_name));
    fs::write(&temporary, &body)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    if let Err(error) = verify_integrity(&body, &entry.integrity) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "The downloaded {package}@{version} tarball failed verification: {error}"
        ));
    }
    // Windows' `rename` refuses to replace an existing file, and the only file
    // here is a stale tarball that just failed verification.
    let _ = fs::remove_file(&target);
    fs::rename(&temporary, &target).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("Failed to store '{}': {error}", target.display())
    })?;
    Ok(target)
}

/// The index may only point at a relative `tgz/...tgz` file. Anything else
/// could escape the download root or smuggle another URL into the request.
fn validate_dist_file(file: &str) -> Result<(), String> {
    let file = file.trim();
    if file.is_empty() {
        return Err("The dist index entry does not name a tarball file".to_string());
    }
    let safe_text = file
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'/'));
    if !safe_text
        || file.contains("..")
        || file.starts_with('/')
        || !file.starts_with("tgz/")
        || !file.ends_with(".tgz")
    {
        return Err(format!("Refusing unsafe dist tarball path '{file}'"));
    }
    Ok(())
}

/// `@scope/name` + `1.2.3` → `scope-name-1.2.3.tgz`; only `[A-Za-z0-9._-]`
/// survive and repeated separators collapse into one dash.
fn dist_tarball_file_name(package: &str, version: &str) -> String {
    format!(
        "{}-{}.tgz",
        sanitize_name_part(package),
        sanitize_name_part(version)
    )
}

fn sanitize_name_part(raw: &str) -> String {
    let mut sanitized = String::new();
    for character in raw.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            sanitized.push(character);
        } else if !sanitized.ends_with('-') {
            sanitized.push('-');
        }
    }
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{}.{nanos}", std::process::id())
}

fn temporary_tarball_name(file_name: &str) -> String {
    format!(".{file_name}.{}.tmp", unique_token())
}

fn unique_temporary_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("dist-index.json");
    path.with_file_name(format!(".{file_name}.{}.tmp", unique_token()))
}

/// A redirect must not move either the index or a tarball to another origin:
/// the integrity value would otherwise come from the same redirected source.
fn is_official_dist_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(DIST_HOST)
        && url.port_or_known_default() == Some(443)
}

fn ensure_official_dist_response(response: &reqwest::Response) -> Result<(), String> {
    if is_official_dist_url(response.url()) {
        Ok(())
    } else {
        Err(format!(
            "Refusing a Magpie dist response from unexpected host '{}'",
            response.url()
        ))
    }
}

/// Verify an npm-style `sha512-<base64>` integrity string.
pub fn verify_integrity(bytes: &[u8], integrity: &str) -> Result<(), String> {
    let encoded = integrity.trim().strip_prefix("sha512-").ok_or_else(|| {
        format!("Unsupported dist integrity '{integrity}' (expected sha512-<base64>)")
    })?;
    let expected = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("Invalid dist integrity value: {error}"))?;
    if expected.len() != 64 {
        return Err(format!(
            "Invalid dist integrity value: expected a 64-byte sha512 digest, got {} bytes",
            expected.len()
        ));
    }
    let actual = Sha512::digest(bytes);
    if actual.as_slice() != expected.as_slice() {
        return Err("The dist tarball sha512 does not match the index".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE_DAY_CARD: &str = "@magpie-community/page-day-card";

    fn sample_index() -> DistIndex {
        serde_json::from_value(json!({
            "version": 1,
            "packages": {
                PAGE_DAY_CARD: {
                    "time": "2026-01-01T00:00:00Z",
                    "versions": {
                        "0.3.4": {
                            "file": "tgz/magpie-community-page-day-card-0.3.4.tgz",
                            "integrity": "sha512-AAAA",
                            "time": "2026-01-01T00:00:00Z"
                        },
                        "0.3.5": {
                            "file": "tgz/magpie-community-page-day-card-0.3.5.tgz",
                            "integrity": "sha512-BBBB"
                        },
                        "0.4.0-beta.1": {
                            "file": "tgz/magpie-community-page-day-card-0.4.0-beta.1.tgz",
                            "integrity": "sha512-CCCC"
                        }
                    }
                },
                "plain": {
                    "versions": {
                        "0.9.0": { "file": "tgz/plain-0.9.0.tgz", "integrity": "sha512-AAAA" },
                        "0.10.0": { "file": "tgz/plain-0.10.0.tgz", "integrity": "sha512-BBBB" },
                        "not-a-version": { "file": "tgz/plain-x.tgz", "integrity": "sha512-CCCC" }
                    }
                },
                "prerelease-only": {
                    "versions": {
                        "1.0.0-alpha.1": { "file": "tgz/pre-1.0.0-alpha.1.tgz", "integrity": "sha512-AAAA" },
                        "1.0.0-beta.2": { "file": "tgz/pre-1.0.0-beta.2.tgz", "integrity": "sha512-BBBB" },
                        "1.0.0-beta.10": { "file": "tgz/pre-1.0.0-beta.10.tgz", "integrity": "sha512-CCCC" }
                    }
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn parses_the_index_and_looks_up_exact_versions() {
        let index = sample_index();
        let entry = index.version(PAGE_DAY_CARD, "0.3.5").unwrap();
        assert_eq!(entry.file, "tgz/magpie-community-page-day-card-0.3.5.tgz");
        assert_eq!(entry.integrity, "sha512-BBBB");
        assert!(index.version(PAGE_DAY_CARD, "9.9.9").is_none());
        assert!(index.version("missing", "1.0.0").is_none());
    }

    #[test]
    fn latest_version_prefers_the_highest_stable_release() {
        let index = sample_index();
        assert_eq!(
            index.latest_version(PAGE_DAY_CARD).as_deref(),
            Some("0.3.5")
        );
        assert_eq!(index.latest_version("plain").as_deref(), Some("0.10.0"));
        assert_eq!(index.latest_version("missing"), None);
    }

    #[test]
    fn latest_version_falls_back_to_the_highest_prerelease() {
        let index = sample_index();
        assert_eq!(
            index.latest_version("prerelease-only").as_deref(),
            Some("1.0.0-beta.10")
        );
    }

    #[test]
    fn resolve_version_handles_exact_latest_and_missing_versions() {
        let index = sample_index();
        let (version, entry) = resolve_version(&index, PAGE_DAY_CARD, Some("0.3.4")).unwrap();
        assert_eq!(version, "0.3.4");
        assert_eq!(entry.file, "tgz/magpie-community-page-day-card-0.3.4.tgz");

        let (version, _) = resolve_version(&index, PAGE_DAY_CARD, Some("latest")).unwrap();
        assert_eq!(version, "0.3.5");
        let (version, _) = resolve_version(&index, PAGE_DAY_CARD, Some("")).unwrap();
        assert_eq!(version, "0.3.5");
        let (version, _) = resolve_version(&index, PAGE_DAY_CARD, None).unwrap();
        assert_eq!(version, "0.3.5");

        assert!(resolve_version(&index, PAGE_DAY_CARD, Some("9.9.9")).is_err());
        assert!(resolve_version(&index, "missing", None).is_err());
    }

    #[test]
    fn integrity_accepts_a_matching_sha512_and_rejects_tampering() {
        let bytes = b"verified tarball bytes";
        let digest = Sha512::digest(bytes);
        let integrity = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        );
        verify_integrity(bytes, &integrity).unwrap();
        assert!(verify_integrity(b"tampered tarball bytes", &integrity).is_err());
        assert!(verify_integrity(bytes, "sha1-AAAA").is_err());
        assert!(verify_integrity(bytes, "sha512-not-base64!!").is_err());
        assert!(verify_integrity(bytes, "sha512-AAAA").is_err());
    }

    #[test]
    fn tarball_file_names_are_sanitized() {
        assert_eq!(
            dist_tarball_file_name(PAGE_DAY_CARD, "0.3.5"),
            "magpie-community-page-day-card-0.3.5.tgz"
        );
        for hostile in ["../../evil", "a/b\\c", "C:/Windows", " "] {
            let name = dist_tarball_file_name(hostile, "1.0.0");
            assert!(!name.contains('/'), "{name}");
            assert!(!name.contains('\\'), "{name}");
            assert!(!name.contains(':'), "{name}");
            assert!(name.ends_with("-1.0.0.tgz"), "{name}");
        }
    }

    #[test]
    fn dist_file_paths_must_stay_inside_the_tgz_directory() {
        validate_dist_file("tgz/magpie-community-page-day-card-0.3.5.tgz").unwrap();
        for hostile in [
            "",
            "../outside.tgz",
            "tgz/../../outside.tgz",
            "/absolute.tgz",
            "https://evil.example/x.tgz",
            "tgz\\x.tgz",
            "tgz/C:/x.tgz",
            "tgz/x.zip",
            "other/x.tgz",
        ] {
            assert!(validate_dist_file(hostile).is_err(), "{hostile}");
        }
    }

    #[test]
    fn only_official_community_packages_use_the_dist_fallback() {
        assert!(is_dist_package(PAGE_DAY_CARD));
        assert!(!is_dist_package("@other/page-day-card"));
        assert!(!is_dist_package("page-day-card"));
        assert!(!is_dist_package("@magpie-community"));
    }

    #[test]
    fn index_cache_round_trips() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("cache").join("dist.json");
        let index = sample_index();

        write_index_cache(&path, 123, &index).unwrap();
        let cached = read_index_cache(&path).unwrap();
        assert_eq!(cached.fetched_at, 123);
        assert_eq!(
            cached.index.latest_version(PAGE_DAY_CARD).as_deref(),
            Some("0.3.5")
        );

        fs::write(&path, b"not json").unwrap();
        assert!(read_index_cache(&path).is_none());
    }

    #[test]
    fn dist_responses_must_stay_on_the_official_host() {
        let allowed = reqwest::Url::parse(
            "https://raw.githubusercontent.com/magpie-community/plugins/dist/index.json",
        )
        .unwrap();
        assert!(is_official_dist_url(&allowed));
        for hostile in [
            "https://evil.example/plugins/dist/index.json",
            "http://raw.githubusercontent.com/magpie-community/plugins/dist/index.json",
            "https://raw.githubusercontent.com:8443/magpie-community/plugins/dist/index.json",
        ] {
            let redirected = reqwest::Url::parse(hostile).unwrap();
            assert!(!is_official_dist_url(&redirected), "{hostile}");
        }
    }
}
