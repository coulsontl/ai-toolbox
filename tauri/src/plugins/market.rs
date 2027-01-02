//! Magpie-compatible market registries, merging and npm metadata.
//!
//! A market is a `registry.json` in the shape Magpie publishes: a top-level
//! `plugins` array whose entries name an npm package and describe what it
//! contributes. Every source is fetched through the application HTTP client so
//! the user's proxy setting applies, cached under `plugins/cache/markets`, and
//! the built-in source has a compiled-in snapshot for offline use.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::update_mirror::apply_update_github_mirror;

use super::dist;
use super::paths::PluginPaths;
use super::types::{InstalledPluginRecord, MarketPluginListing, MarketSourceRecord, PluginKind};

pub const BUILTIN_MARKET_ID: &str = "magpie-community";
pub const BUILTIN_MARKET_NAME: &str = "Magpie Community";
pub const BUILTIN_MARKET_URL: &str =
    "https://raw.githubusercontent.com/magpie-community/plugins/main/registry.json";

/// The second built-in market: Magpie's official community repository publishes
/// a scheduled `dist/tagged.json` catalog of GitHub-discovered plugins.
pub const GITHUB_DISCOVER_MARKET_ID: &str = "magpie-github-discover";
pub const GITHUB_DISCOVER_MARKET_NAME: &str = "GitHub Community";
pub const GITHUB_DISCOVER_MARKET_URL: &str =
    "https://raw.githubusercontent.com/magpie-community/plugins/dist/tagged.json";
pub const GITHUB_DISCOVER_FALLBACK_URL: &str = "https://usemagpie.ai/api/plugins/tagged";

/// Hard cap for one registry response. A market is a list of package names and
/// short summaries; anything larger is a misconfigured URL or a hostile server.
pub const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;

/// The tagged catalog is much larger than the curated registry (hundreds of
/// community entries, each optionally carrying a small inline icon).
pub const MAX_TAGGED_CATALOG_BYTES: usize = 16 * 1024 * 1024;
/// Largest inline `data:image/...` icon kept from the tagged catalog.
pub const MAX_INLINE_ICON_BYTES: usize = 16 * 1024;
/// Largest `https://` icon URL kept from the tagged catalog.
const MAX_CATALOG_ICON_URL_BYTES: usize = 2048;

pub fn is_builtin_market_id(id: &str) -> bool {
    id == BUILTIN_MARKET_ID || id == GITHUB_DISCOVER_MARKET_ID
}

const REGISTRY_FETCH_TIMEOUT_SECS: u64 = 20;
const NPM_REQUEST_TIMEOUT_SECS: u64 = 6;
const NPM_SEARCH_TIMEOUT_SECS: u64 = 10;
const NPM_CONCURRENCY: usize = 6;
pub const NPM_CACHE_TTL_SECS: i64 = 3600;

/// How long a market source's cached registry stays fresh before the
/// background pass silently refreshes it.
pub const MARKET_CACHE_TTL_SECS: i64 = 6 * 3600;

/// Whether a market source's cached registry is missing, unreadable or at
/// least [`MARKET_CACHE_TTL_SECS`] old.
pub fn is_market_cache_stale(source: &MarketSourceRecord, now: DateTime<Utc>) -> bool {
    let Some(last_synced_at) = source
        .last_synced_at
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    else {
        return true;
    };
    now.signed_duration_since(last_synced_at.with_timezone(&Utc))
        >= chrono::Duration::seconds(MARKET_CACHE_TTL_SECS)
}

const NPM_DOWNLOADS_BASE_URL: &str = "https://api.npmjs.org";
const NPM_SEARCH_PAGE_SIZE: usize = 30;

/// The built-in snapshot, embedded at compile time so an offline first launch
/// still has a browsable market.
pub const FALLBACK_MARKET_JSON: &str = include_str!("../../resources/magpie_market_fallback.json");

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MarketListing {
    pub package: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub community: bool,
    #[serde(default)]
    pub replaces: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub summary: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stars: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unverified: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Serialize, Deserialize)]
struct RegistryFile {
    plugins: Vec<MarketListing>,
}

/// The published community discovery catalog (`dist/tagged.json`).
#[derive(Debug, Deserialize)]
struct TaggedCatalogFile {
    version: u32,
    #[serde(default, rename = "generated")]
    _generated: String,
    #[serde(default)]
    plugins: Vec<TaggedCatalogEntry>,
}

#[derive(Debug, Default, Deserialize)]
struct TaggedCatalogEntry {
    #[serde(default)]
    spec: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    stars: u64,
    #[serde(default)]
    license: String,
    #[serde(default, rename = "pkgLicense")]
    pkg_license: String,
    #[serde(default)]
    pushed: String,
    #[serde(default)]
    package: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    summary: BTreeMap<String, String>,
}

fn package_name_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^(@[a-z0-9][a-z0-9._~-]*/)?[a-z0-9][a-z0-9._~-]*$")
            .expect("package name regex is valid")
    })
}

pub fn is_valid_package_name(name: &str) -> bool {
    package_name_regex().is_match(name)
}

/// Accept a plain HTTP(S) registry URL or `github:owner/repo`, which is
/// normalized to the raw file on the repository's `main` branch.
pub fn normalize_market_url(input: &str) -> Result<String, String> {
    let value = input.trim();
    if value.is_empty() {
        return Err("Market URL cannot be empty".to_string());
    }

    if let Some(rest) = value.strip_prefix("github:") {
        let rest = rest.split('#').next().unwrap_or("");
        let (owner, repo) = rest
            .split_once('/')
            .ok_or_else(|| "github: sources must be github:owner/repo".to_string())?;
        if !is_valid_github_part(owner) || !is_valid_github_part(repo) {
            return Err("github: sources must be github:owner/repo".to_string());
        }
        return Ok(format!(
            "https://raw.githubusercontent.com/{owner}/{repo}/main/registry.json"
        ));
    }

    let parsed =
        url::Url::parse(value).map_err(|error| format!("Invalid market URL '{value}': {error}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!("Market URL '{value}' must use http or https"));
    }
    if parsed.host_str().is_none() {
        return Err(format!("Market URL '{value}' has no host"));
    }
    Ok(value.to_string())
}

fn is_valid_github_part(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

/// Parse a registry body. Individual entries with an invalid package name are
/// skipped (one typo must not take the whole market down); a missing `plugins`
/// array or a body with no valid entry is rejected.
pub fn parse_registry(bytes: &[u8]) -> Result<Vec<MarketListing>, String> {
    parse_registry_with_limit(bytes, MAX_REGISTRY_BYTES)
}

/// Same as [`parse_registry`] with an explicit size cap. Local market caches
/// use the larger tagged-catalog limit while external standard registries keep
/// [`MAX_REGISTRY_BYTES`].
fn parse_registry_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Vec<MarketListing>, String> {
    if bytes.len() > max_bytes {
        return Err(format!(
            "Market registry is {} bytes; the limit is {}",
            bytes.len(),
            max_bytes
        ));
    }

    let registry: RegistryFile = serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid market registry JSON: {error}"))?;

    let mut listings = Vec::new();
    for mut listing in registry.plugins {
        let package = listing.package.trim().to_string();
        if !is_valid_package_name(&package) {
            continue;
        }
        listing.package = package.clone();
        if listing.name.trim().is_empty() {
            listing.name = package;
        }
        listings.push(listing);
    }

    if listings.is_empty() {
        return Err("The market registry has no valid plugins".to_string());
    }
    Ok(listings)
}

fn trimmed_non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn sanitize_catalog_icon(raw: &str) -> String {
    let icon = raw.trim();
    if icon.is_empty() {
        return String::new();
    }
    if icon.starts_with("https://") && icon.len() <= MAX_CATALOG_ICON_URL_BYTES {
        return icon.to_string();
    }
    if icon.starts_with("data:image/") && icon.len() <= MAX_INLINE_ICON_BYTES {
        return icon.to_string();
    }
    String::new()
}

/// Parse the community discovery catalog (`dist/tagged.json`).
///
/// Entries failing validation (invalid repository/package, a `spec` that does
/// not match the repository or package, or an unknown `kind`) are skipped
/// individually. Inline data icons larger than [`MAX_INLINE_ICON_BYTES`] and
/// non-https / non-data schemes are dropped. Listings are sorted by `stars`
/// descending, then package name ascending.
pub fn parse_tagged_catalog(bytes: &[u8]) -> Result<Vec<MarketListing>, String> {
    if bytes.len() > MAX_TAGGED_CATALOG_BYTES {
        return Err(format!(
            "Tagged catalog is {} bytes; the limit is {}",
            bytes.len(),
            MAX_TAGGED_CATALOG_BYTES
        ));
    }

    let catalog: TaggedCatalogFile = serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid tagged catalog JSON: {error}"))?;
    if catalog.version != 1 {
        return Err(format!(
            "Unsupported tagged catalog version {}; expected version 1",
            catalog.version
        ));
    }

    let mut listings = Vec::new();
    for entry in &catalog.plugins {
        let package = entry.package.trim();
        if !is_valid_package_name(package) {
            continue;
        }
        let repo = entry.repo.trim();
        let Some((owner, repo_name)) = repo.split_once('/') else {
            continue;
        };
        if repo_name.contains('/')
            || !is_valid_github_part(owner)
            || !is_valid_github_part(repo_name)
        {
            continue;
        }
        let spec = entry.spec.trim();
        if spec != format!("github:{repo}") && spec != package {
            continue;
        }
        let normalized_kind = entry.kind.trim().to_ascii_lowercase();
        if !matches!(
            normalized_kind.as_str(),
            "" | "provider" | "middleware" | "hooks" | "page" | "agent" | "privacy" | "tools"
        ) {
            continue;
        }

        let name = match trimmed_non_empty(&entry.name) {
            Some(name) => name,
            None => package.to_string(),
        };
        let url = entry.url.trim();
        let repository = if url.starts_with("https://github.com/") {
            url.to_string()
        } else {
            format!("https://github.com/{repo}")
        };
        let summary: BTreeMap<String, String> = entry
            .summary
            .iter()
            .filter_map(|(key, value)| {
                let key = key.trim();
                let value = value.trim();
                (!key.is_empty() && !value.is_empty())
                    .then(|| (key.to_string(), value.to_string()))
            })
            .collect();

        listings.push(MarketListing {
            package: package.to_string(),
            name,
            icon: sanitize_catalog_icon(&entry.icon),
            providers: Vec::new(),
            community: false,
            replaces: String::new(),
            kind: entry.kind.trim().to_string(),
            summary,
            install_spec: Some(spec.to_string()),
            description: trimmed_non_empty(&entry.description),
            version: trimmed_non_empty(&entry.version),
            repository: Some(repository),
            license: trimmed_non_empty(&entry.license)
                .or_else(|| trimmed_non_empty(&entry.pkg_license)),
            owner: trimmed_non_empty(&entry.owner),
            stars: Some(entry.stars),
            pushed_at: trimmed_non_empty(&entry.pushed),
            unverified: true,
        });
    }

    if listings.is_empty() {
        return Err("The tagged catalog has no valid plugins".to_string());
    }
    listings.sort_by(|left, right| {
        right
            .stars
            .unwrap_or(0)
            .cmp(&left.stars.unwrap_or(0))
            .then_with(|| left.package.cmp(&right.package))
    });
    Ok(listings)
}

/// The compiled-in snapshot, parsed once per call site. It is only used after a
/// live fetch of the built-in source fails.
pub fn fallback_market_listings() -> Vec<MarketListing> {
    match parse_registry(FALLBACK_MARKET_JSON.as_bytes()) {
        Ok(listings) => listings,
        Err(error) => {
            log::warn!("Built-in Magpie market snapshot is invalid: {error}");
            Vec::new()
        }
    }
}

/// Download and parse one registry, enforcing the size cap while streaming so
/// a chunked response cannot exhaust memory before the check runs.
pub async fn fetch_registry(client: &Client, url: &str) -> Result<Vec<MarketListing>, String> {
    fetch_registry_with_mirror(client, url, None).await
}

/// Same as [`fetch_registry`], with a GitHub mirror to fall back to when the
/// direct request finally fails.
///
/// Only GitHub-hosted registries are rewritten: a custom market on another
/// origin keeps its exact URL, because a mirror configured for GitHub has no
/// meaning for it.
pub async fn fetch_registry_with_mirror(
    client: &Client,
    url: &str,
    mirror: Option<&str>,
) -> Result<Vec<MarketListing>, String> {
    let mirror = github_registry_mirror(url, mirror);
    fetch_registry_from(
        client,
        url,
        mirror.as_deref(),
        &dist::default_retry_delays(),
    )
    .await
}

/// Download and parse the community discovery catalog, falling back to the
/// configured GitHub mirror and, for the default catalog URL, to the public
/// `usemagpie.ai` endpoint.
pub async fn fetch_tagged_catalog_with_mirror(
    client: &Client,
    url: &str,
    mirror: Option<&str>,
) -> Result<Vec<MarketListing>, String> {
    let mirror = github_registry_mirror(url, mirror);
    match fetch_catalog_from(
        client,
        url,
        mirror.as_deref(),
        &dist::default_retry_delays(),
        MAX_TAGGED_CATALOG_BYTES,
        "Tagged catalog",
        parse_tagged_catalog,
    )
    .await
    {
        Ok(listings) => Ok(listings),
        Err(error) if url == GITHUB_DISCOVER_MARKET_URL => {
            log::info!(
                "Falling back to the public tagged catalog endpoint {}",
                dist::redact_url_userinfo(GITHUB_DISCOVER_FALLBACK_URL)
            );
            fetch_catalog_from(
                client,
                GITHUB_DISCOVER_FALLBACK_URL,
                None,
                &dist::default_retry_delays(),
                MAX_TAGGED_CATALOG_BYTES,
                "Tagged catalog",
                parse_tagged_catalog,
            )
            .await
            .map_err(|fallback_error| {
                format!("{error}. The public tagged catalog fallback also failed: {fallback_error}")
            })
        }
        Err(error) => Err(error),
    }
}

fn github_registry_mirror(url: &str, mirror: Option<&str>) -> Option<String> {
    if is_github_registry_url(url) {
        dist::normalize_github_mirror(mirror)
    } else {
        None
    }
}

fn is_github_registry_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "raw.githubusercontent.com" || host == "github.com")
}

enum RegistryAttemptError {
    Retryable(String),
    Fatal(String),
}

fn classify_reqwest_error(error: reqwest::Error) -> RegistryAttemptError {
    let retryable = dist::is_retryable_reqwest_error(&error);
    let message = dist::format_reqwest_error(&error.without_url());
    if retryable {
        RegistryAttemptError::Retryable(message)
    } else {
        RegistryAttemptError::Fatal(message)
    }
}

type CatalogParser = fn(&[u8]) -> Result<Vec<MarketListing>, String>;

async fn fetch_registry_from(
    client: &Client,
    url: &str,
    mirror: Option<&str>,
    retry_delays: &[Duration],
) -> Result<Vec<MarketListing>, String> {
    fetch_catalog_from(
        client,
        url,
        mirror,
        retry_delays,
        MAX_REGISTRY_BYTES,
        "Market registry",
        parse_registry,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_catalog_from(
    client: &Client,
    url: &str,
    mirror: Option<&str>,
    retry_delays: &[Duration],
    max_bytes: usize,
    label: &str,
    parse: CatalogParser,
) -> Result<Vec<MarketListing>, String> {
    match fetch_catalog_with_retries(client, url, retry_delays, max_bytes, label, parse).await {
        Ok(listings) => Ok(listings),
        Err(direct_error) => {
            let Some(mirror) = mirror.map(str::trim).filter(|mirror| !mirror.is_empty()) else {
                return Err(direct_error);
            };
            let mirror_url = apply_update_github_mirror(url, mirror);
            log::info!(
                "Falling back to the configured GitHub mirror for {label} {}: {}",
                dist::redact_url_userinfo(url),
                dist::redact_url_userinfo(&mirror_url)
            );
            let mirror_retry_delays = &retry_delays[..retry_delays.len().min(1)];
            match fetch_catalog_with_retries(
                client,
                &mirror_url,
                mirror_retry_delays,
                max_bytes,
                label,
                parse,
            )
            .await
            {
                Ok(listings) => Ok(listings),
                Err(mirror_error) => Err(format!(
                    "{direct_error}. The configured GitHub mirror also failed: {mirror_error}"
                )),
            }
        }
    }
}

async fn fetch_catalog_with_retries(
    client: &Client,
    url: &str,
    retry_delays: &[Duration],
    max_bytes: usize,
    label: &str,
    parse: CatalogParser,
) -> Result<Vec<MarketListing>, String> {
    let attempts = retry_delays.len() + 1;
    let mut last_error = String::new();
    for attempt in 0..attempts {
        match fetch_catalog_once(client, url, max_bytes, label, parse).await {
            Ok(listings) => return Ok(listings),
            Err(RegistryAttemptError::Fatal(error)) => return Err(error),
            Err(RegistryAttemptError::Retryable(error)) => {
                last_error = error;
                if attempt + 1 < attempts {
                    tokio::time::sleep(retry_delays[attempt]).await;
                }
            }
        }
    }
    Err(last_error)
}

async fn fetch_catalog_once(
    client: &Client,
    url: &str,
    max_bytes: usize,
    label: &str,
    parse: CatalogParser,
) -> Result<Vec<MarketListing>, RegistryAttemptError> {
    let safe_url = dist::redact_url_userinfo(url);
    let response = client
        .get(url)
        .timeout(Duration::from_secs(REGISTRY_FETCH_TIMEOUT_SECS))
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "ai-toolbox")
        .send()
        .await
        .map_err(classify_reqwest_error)?;

    let status = response.status();
    if !status.is_success() {
        let message = format!("{label} {safe_url} returned HTTP {status}");
        return Err(if dist::is_retryable_http_status(status) {
            RegistryAttemptError::Retryable(message)
        } else {
            RegistryAttemptError::Fatal(message)
        });
    }
    if let Some(length) = response.content_length() {
        if length > max_bytes as u64 {
            return Err(RegistryAttemptError::Fatal(format!(
                "{label} {safe_url} is {length} bytes; the limit is {max_bytes}"
            )));
        }
    }

    let mut response = response;
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > max_bytes {
                    return Err(RegistryAttemptError::Fatal(format!(
                        "{label} {safe_url} exceeded the {max_bytes}-byte limit"
                    )));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(error) => return Err(classify_reqwest_error(error)),
        }
    }
    parse(&body).map_err(RegistryAttemptError::Fatal)
}

pub fn write_market_cache(
    paths: &PluginPaths,
    market_id: &str,
    listings: &[MarketListing],
) -> Result<(), String> {
    let path = paths.market_cache_path(market_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let bytes = serde_json::to_vec(&RegistryFile {
        plugins: listings.to_vec(),
    })
    .map_err(|error| format!("Failed to serialize market cache: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, &bytes)
        .map_err(|error| format!("Failed to write {}: {error}", temporary.display()))?;
    std::fs::rename(&temporary, &path)
        .map_err(|error| format!("Failed to replace {}: {error}", path.display()))
}

pub fn read_market_cache(paths: &PluginPaths, market_id: &str) -> Option<Vec<MarketListing>> {
    let bytes = std::fs::read(paths.market_cache_path(market_id)).ok()?;
    // Local caches may hold the much larger tagged discovery catalog.
    parse_registry_with_limit(&bytes, MAX_TAGGED_CATALOG_BYTES).ok()
}

/// Cheap description of the files behind [`local_market_metadata_shared`]:
/// `(file_name, byte_len, modified)` for every `.json` in the market cache
/// directory, sorted by file name. A single `read_dir` + `stat` per call is
/// enough to notice a cache file being added, replaced or edited.
pub(crate) type MarketCacheDirFingerprint = Vec<(String, u64, Option<std::time::SystemTime>)>;

pub(crate) fn local_market_metadata_fingerprint(
    paths: &PluginPaths,
) -> MarketCacheDirFingerprint {
    let Ok(entries) = std::fs::read_dir(paths.market_cache_dir()) else {
        return Vec::new();
    };
    let mut fingerprint = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        fingerprint.push((
            file_name.to_string(),
            metadata.len(),
            metadata.modified().ok(),
        ));
    }
    fingerprint.sort_by(|left, right| left.0.cmp(&right.0));
    fingerprint
}

struct LocalMarketMetadataCacheEntry {
    fingerprint: MarketCacheDirFingerprint,
    index: Arc<HashMap<String, MarketListing>>,
}

static LOCAL_MARKET_METADATA_CACHE: OnceLock<
    Mutex<HashMap<PathBuf, LocalMarketMetadataCacheEntry>>,
> = OnceLock::new();

fn local_market_metadata_cache(
) -> &'static Mutex<HashMap<PathBuf, LocalMarketMetadataCacheEntry>> {
    LOCAL_MARKET_METADATA_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop every cached local market metadata index so a memory trim can reclaim
/// the parsed listings. The mutex stays in place; the next read rebuilds the
/// index from the cache files.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn clear_local_metadata_cache() {
    local_market_metadata_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// Serialize tests that inspect or clear the process-wide metadata cache.
#[cfg(test)]
pub(crate) fn lock_local_metadata_cache_for_test() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the cache currently holds an entry for `paths` (tests only).
#[cfg(test)]
pub(crate) fn has_local_metadata_cache_entry_for_test(paths: &PluginPaths) -> bool {
    local_market_metadata_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&paths.market_cache_dir())
}

fn read_local_market_metadata(paths: &PluginPaths) -> HashMap<String, MarketListing> {
    let mut cache_paths: Vec<PathBuf> = std::fs::read_dir(paths.market_cache_dir())
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    cache_paths.sort();

    let mut batches: Vec<Vec<MarketListing>> = cache_paths
        .iter()
        .filter_map(|path| {
            parse_registry_with_limit(&std::fs::read(path).ok()?, MAX_TAGGED_CATALOG_BYTES).ok()
        })
        .collect();
    batches.push(fallback_market_listings());

    let mut index: HashMap<String, MarketListing> = HashMap::new();
    for listings in batches {
        for listing in listings {
            let entry = index
                .entry(listing.package.clone())
                .or_insert_with(|| MarketListing {
                    package: listing.package.clone(),
                    ..MarketListing::default()
                });
            if entry.name.is_empty() {
                entry.name = listing.name;
            }
            if entry.icon.is_empty() {
                entry.icon = listing.icon;
            }
            if entry.providers.is_empty() {
                entry.providers = listing.providers;
            }
            if entry.summary.is_empty() {
                entry.summary = listing.summary;
            }
        }
    }
    index
}

/// Shared [`local_market_metadata`] index cached per market cache directory.
///
/// While the fingerprint of `plugins/cache/markets/*.json` is unchanged this
/// returns the same `Arc` without reading or parsing any cache file, so the
/// installed-plugin list refresh does not re-parse the multi-megabyte tagged
/// catalog on every poll.
pub(crate) fn local_market_metadata_shared(
    paths: &PluginPaths,
) -> Arc<HashMap<String, MarketListing>> {
    let cache_dir = paths.market_cache_dir();
    let fingerprint = local_market_metadata_fingerprint(paths);
    {
        let cache = local_market_metadata_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = cache.get(&cache_dir) {
            if entry.fingerprint == fingerprint {
                return Arc::clone(&entry.index);
            }
        }
    }
    let index = Arc::new(read_local_market_metadata(paths));
    let mut cache = local_market_metadata_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Tests create many temporary plugin roots; bound the map so directories
    // that no longer exist cannot accumulate forever.
    if cache.len() >= 32 && !cache.contains_key(&cache_dir) {
        cache.clear();
    }
    cache.insert(
        cache_dir,
        LocalMarketMetadataCacheEntry {
            fingerprint,
            index: Arc::clone(&index),
        },
    );
    index
}

/// Every package this machine's market caches can describe, keyed by package
/// name.
///
/// This is display metadata only: it reads `plugins/cache/markets/*.json` plus
/// the compiled-in built-in snapshot, so it never touches the network, Bun or
/// the market source table. It lets an installed package whose `package.json`
/// has no `magpie` block keep its channel list, icon and summary. Earlier
/// caches win; a later cache only fills fields the first one left empty.
pub fn local_market_metadata(paths: &PluginPaths) -> HashMap<String, MarketListing> {
    (*local_market_metadata_shared(paths)).clone()
}

/// What a refresh produced. `last_error` is set when the list shown is not the
/// one just fetched (fallback snapshot or a previous cache hit).
#[derive(Clone, Debug, Default)]
pub struct MarketFetchOutcome {
    pub listings: Vec<MarketListing>,
    pub last_error: Option<String>,
    pub from_fallback: bool,
}

/// The list to show when a fetch failed: the compiled snapshot for the built-in
/// market, the last cached copy for a custom one, or nothing.
pub fn offline_fallback(
    paths: &PluginPaths,
    source: &MarketSourceRecord,
    error: String,
) -> MarketFetchOutcome {
    if source.id == BUILTIN_MARKET_ID {
        return MarketFetchOutcome {
            listings: fallback_market_listings(),
            last_error: Some(error),
            from_fallback: true,
        };
    }
    if let Some(cached) = read_market_cache(paths, &source.id) {
        return MarketFetchOutcome {
            listings: cached,
            last_error: Some(error),
            from_fallback: false,
        };
    }
    MarketFetchOutcome {
        listings: Vec::new(),
        last_error: Some(error),
        from_fallback: false,
    }
}

/// Fetch one source, falling back to [`offline_fallback`] on failure.
pub async fn refresh_market_source(
    client: &Client,
    paths: &PluginPaths,
    source: &MarketSourceRecord,
) -> MarketFetchOutcome {
    refresh_market_source_with_mirror(client, paths, source, None).await
}

/// Same as [`refresh_market_source`], with a GitHub mirror for GitHub-hosted
/// sources.
pub async fn refresh_market_source_with_mirror(
    client: &Client,
    paths: &PluginPaths,
    source: &MarketSourceRecord,
    mirror: Option<&str>,
) -> MarketFetchOutcome {
    let fetched = if source.id == GITHUB_DISCOVER_MARKET_ID {
        fetch_tagged_catalog_with_mirror(client, &source.url, mirror).await
    } else {
        fetch_registry_with_mirror(client, &source.url, mirror).await
    };
    match fetched {
        Ok(listings) => {
            if let Err(error) = write_market_cache(paths, &source.id, &listings) {
                log::warn!("Failed to cache market {}: {error}", source.id);
            }
            MarketFetchOutcome {
                listings,
                last_error: None,
                from_fallback: false,
            }
        }
        Err(error) => offline_fallback(paths, source, error),
    }
}

fn listing_to_market_plugin(listing: &MarketListing) -> MarketPluginListing {
    MarketPluginListing {
        package: listing.package.clone(),
        name: listing.name.clone(),
        icon: listing.icon.clone(),
        providers: listing.providers.clone(),
        community: listing.community,
        replaces: (!listing.replaces.trim().is_empty()).then(|| listing.replaces.clone()),
        kind: listing.kind.clone(),
        summary: listing.summary.clone(),
        install_spec: listing.install_spec.clone(),
        description: listing.description.clone().unwrap_or_default(),
        latest_version: listing.version.clone(),
        repository: listing.repository.clone(),
        license: listing.license.clone(),
        owner: listing.owner.clone(),
        stars: listing.stars,
        pushed_at: listing.pushed_at.clone(),
        unverified: listing.unverified,
        ..MarketPluginListing::default()
    }
}

/// Merge every source into one list keyed by package name.
///
/// First sighting wins for metadata and position; later sources only add their
/// id to `market_ids`, preserving source order. Installed state comes from the
/// package-name map so a plugin installed before any market was refreshed still
/// shows as installed.
pub fn merge_market_listings(
    markets: &[(String, Vec<MarketListing>)],
    installed: &HashMap<String, InstalledPluginRecord>,
) -> Vec<MarketPluginListing> {
    let mut merged: Vec<MarketPluginListing> = Vec::new();
    let mut index_by_package: HashMap<String, usize> = HashMap::new();

    for (market_id, listings) in markets {
        for listing in listings {
            if let Some(index) = index_by_package.get(&listing.package).copied() {
                let entry = &mut merged[index];
                if !entry.market_ids.iter().any(|id| id == market_id) {
                    entry.market_ids.push(market_id.clone());
                }
                continue;
            }

            let mut entry = listing_to_market_plugin(listing);
            entry.market_ids = vec![market_id.clone()];
            let installed_match = installed.get(&listing.package).or_else(|| {
                listing
                    .install_spec
                    .as_deref()
                    .and_then(|spec| installed.values().find(|record| record.spec == spec))
            });
            if let Some(installed) = installed_match {
                entry.installed = true;
                entry.installed_version = Some(installed.version.clone());
            }
            index_by_package.insert(listing.package.clone(), merged.len());
            merged.push(entry);
        }
    }

    merged
}

/// Names a listing goes by, lower-cased, matching Magpie's `callNames`: its
/// package, bare package name, short name, shown name with and without
/// spaces, the subscription it replaces and the providers it serves.
fn community_call_names(listing: &MarketListing) -> Vec<String> {
    fn bare_name(package: &str) -> &str {
        package.rsplit(['/', '\\']).next().unwrap_or(package)
    }
    fn short_name(package: &str) -> String {
        let bare = bare_name(package);
        let mut stripped = bare;
        for prefix in ["middleware-", "opencode-", "tools-", "page-", "agent-"] {
            if let Some(rest) = bare.strip_prefix(prefix) {
                if !rest.is_empty() {
                    stripped = rest;
                    break;
                }
            }
        }
        stripped.strip_suffix("-auth").unwrap_or(stripped).to_string()
    }
    let shown = listing.name.trim().to_lowercase();
    let mut names = vec![
        listing.package.to_lowercase(),
        bare_name(&listing.package).to_lowercase(),
        short_name(&listing.package).to_lowercase(),
        shown.clone(),
        shown.replace(' ', ""),
        shown.replace(' ', "-"),
        listing.replaces.trim().to_lowercase(),
    ];
    names.extend(
        listing
            .providers
            .iter()
            .map(|provider| provider.trim().to_lowercase()),
    );
    names.retain(|name| !name.is_empty());
    names
}

/// Resolve a community short or display name against cached market listings.
/// Matching is exact and case-insensitive; a name shared by more than one
/// package is reported as ambiguous instead of guessing.
pub fn resolve_community_listing_spec(
    listings: &[MarketListing],
    name: &str,
) -> Result<Option<String>, String> {
    let key = name.trim().to_lowercase();
    if key.is_empty() {
        return Ok(None);
    }
    let mut matches = Vec::new();
    let mut seen = HashSet::new();
    for listing in listings {
        if community_call_names(listing).iter().any(|candidate| candidate == &key)
            && seen.insert(listing.package.clone())
        {
            matches.push(listing);
        }
    }
    match matches.as_slice() {
        [] => Ok(None),
        [listing] => Ok(Some(
            listing
                .install_spec
                .as_deref()
                .map(str::trim)
                .filter(|spec| !spec.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| listing.package.clone()),
        )),
        _ => {
            let mut packages: Vec<&str> = matches
                .iter()
                .map(|listing| listing.package.as_str())
                .collect();
            packages.sort_unstable();
            Err(format!(
                "'{name}' names more than one community plugin: {}; give the full package name",
                packages.join(", ")
            ))
        }
    }
}

/// Apply the discovery page's `search` and `kind` filters.
///
/// `kind` accepts the same values the UI uses: `provider` matches provider and
/// both listings, `middleware` matches middleware and both, and `both` matches
/// only packages that declare both entries.
pub fn filter_market_listings(
    listings: Vec<MarketPluginListing>,
    search: Option<&str>,
    kind: Option<&str>,
) -> Vec<MarketPluginListing> {
    let needle = search
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let kind = kind
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("all"))
        .map(str::to_lowercase);

    listings
        .into_iter()
        .filter(|listing| {
            if let Some(needle) = &needle {
                let mut haystack = format!(
                    "{} {} {} {}",
                    listing.package, listing.name, listing.description, listing.kind
                );
                if let Some(owner) = &listing.owner {
                    haystack.push(' ');
                    haystack.push_str(owner);
                }
                if let Some(spec) = &listing.install_spec {
                    haystack.push(' ');
                    haystack.push_str(spec);
                }
                if let Some(repository) = &listing.repository {
                    haystack.push(' ');
                    haystack.push_str(repository);
                }
                for value in listing.summary.values() {
                    haystack.push(' ');
                    haystack.push_str(value);
                }
                for provider in &listing.providers {
                    haystack.push(' ');
                    haystack.push_str(provider);
                }
                if !haystack.to_lowercase().contains(needle) {
                    return false;
                }
            }

            let Some(kind) = &kind else {
                return true;
            };
            let entry_kind = PluginKind::from_listing_kind(&listing.kind);
            match kind.as_str() {
                "provider" => matches!(entry_kind, PluginKind::Provider | PluginKind::Both),
                "middleware" => {
                    matches!(entry_kind, PluginKind::Middleware | PluginKind::Both)
                }
                "both" => matches!(entry_kind, PluginKind::Both),
                "page" => matches!(entry_kind, PluginKind::Page),
                "agent" => matches!(entry_kind, PluginKind::Agent),
                "extension" => matches!(entry_kind, PluginKind::Extension),
                other => listing.kind.eq_ignore_ascii_case(other),
            }
        })
        .collect()
}

// ---- npm metadata -----------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpmPackageInfo {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub weekly_downloads: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct NpmCacheEntry {
    fetched_at: i64,
    /// npm answered 404 for this package at `fetched_at`; old cache entries
    /// default to "known" so they keep their previous behaviour.
    #[serde(default)]
    missing: bool,
    #[serde(default)]
    info: NpmPackageInfo,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct NpmInfoCache {
    #[serde(default)]
    packages: HashMap<String, NpmCacheEntry>,
}

fn load_npm_cache(path: &Path) -> NpmInfoCache {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_npm_cache(path: &Path, cache: &NpmInfoCache) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(parent) {
        log::warn!(
            "Failed to create npm cache directory {}: {error}",
            parent.display()
        );
        return;
    }
    let Ok(bytes) = serde_json::to_vec(cache) else {
        return;
    };
    let temporary = path.with_extension("json.tmp");
    if std::fs::write(&temporary, &bytes).is_ok() {
        let _ = std::fs::rename(&temporary, path);
    }
}

fn apply_npm_info(listing: &mut MarketPluginListing, info: &NpmPackageInfo) {
    if !info.version.is_empty() {
        listing.latest_version = Some(info.version.clone());
    }
    if !info.description.is_empty() {
        listing.description = info.description.clone();
    }
    if !info.repository.is_empty() {
        listing.repository = Some(info.repository.clone());
    }
    if !info.homepage.is_empty() {
        listing.homepage = Some(info.homepage.clone());
    }
    if !info.license.is_empty() {
        listing.license = Some(info.license.clone());
    }
    if info.weekly_downloads > 0 {
        listing.weekly_downloads = Some(info.weekly_downloads);
    }
}

fn apply_cached_npm_info(listing: &mut MarketPluginListing, cache: &NpmInfoCache) {
    let Some(entry) = cache.packages.get(&listing.package) else {
        return;
    };
    if entry.missing {
        listing.npm_published = Some(false);
    } else if !entry.info.version.is_empty() {
        apply_npm_info(listing, &entry.info);
        listing.npm_published = Some(true);
    }
}

/// Hide listings npm explicitly reported as missing *and* the official dist
/// branch does not publish. Installed packages and unknown/unchecked ones stay
/// visible, and so does a package whose dist lookup failed (`None`).
pub fn hide_unpublished_listings(listings: &mut Vec<MarketPluginListing>) {
    listings.retain(|listing| {
        !(listing.npm_published == Some(false)
            && listing.dist_published == Some(false)
            && !listing.installed)
    });
}

/// Fill version / description / repository / weekly downloads from npm.
///
/// Cached answers younger than [`NPM_CACHE_TTL_SECS`] are applied without a
/// request. Missing or stale packages are fetched at most [`NPM_CONCURRENCY`]
/// at a time, with a per-request timeout; a failed lookup leaves the listing's
/// registry metadata intact.
pub async fn enrich_listings_with_npm_info(
    client: &Client,
    registry: &str,
    cache_path: &Path,
    listings: &mut [MarketPluginListing],
) {
    let mut cache = load_npm_cache(cache_path);
    let now = chrono::Utc::now().timestamp();

    let mut stale: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for listing in listings.iter_mut() {
        // Unreviewed GitHub community listings carry their own catalog
        // metadata; never fan out npm requests for them.
        if listing.unverified {
            continue;
        }
        let cached_is_fresh = cache
            .packages
            .get(&listing.package)
            .map(|entry| now - entry.fetched_at < NPM_CACHE_TTL_SECS)
            .unwrap_or(false);
        if cached_is_fresh {
            apply_cached_npm_info(listing, &cache);
        } else if seen.insert(listing.package.clone()) {
            stale.push(listing.package.clone());
        }
    }

    if stale.is_empty() {
        return;
    }

    let registry = registry.trim_end_matches('/').to_string();
    let fetched = futures_util::stream::iter(stale.into_iter().map(|package| {
        let client = client.clone();
        let registry = registry.clone();
        async move {
            let info = fetch_npm_info(&client, &registry, &package).await;
            (package, info)
        }
    }))
    .buffer_unordered(NPM_CONCURRENCY)
    .collect::<Vec<_>>()
    .await;

    let mut changed = false;
    for (package, result) in fetched {
        match result {
            Ok(Some(info)) => {
                cache.packages.insert(
                    package,
                    NpmCacheEntry {
                        fetched_at: now,
                        missing: false,
                        info,
                    },
                );
                changed = true;
            }
            Ok(None) => {
                cache.packages.insert(
                    package,
                    NpmCacheEntry {
                        fetched_at: now,
                        missing: true,
                        info: NpmPackageInfo::default(),
                    },
                );
                changed = true;
            }
            // Unknown outcomes are retried on the next refresh.
            Err(_) => {}
        }
    }
    if changed {
        save_npm_cache(cache_path, &cache);
    }

    for listing in listings.iter_mut() {
        if listing.unverified {
            continue;
        }
        apply_cached_npm_info(listing, &cache);
    }
}

/// Fill `dist_published` (and a missing `latest_version`) from the official
/// Magpie dist index.
///
/// Only packages npm explicitly reported as missing are considered; an
/// installed package is skipped because it is visible regardless. When no
/// candidate exists this performs no work and no network request. A dist index
/// failure is logged and leaves `dist_published = None`, so the listing stays
/// visible rather than disappearing on a transient error.
pub async fn enrich_listings_with_dist_info(
    client: &Client,
    paths: &PluginPaths,
    listings: &mut [MarketPluginListing],
) {
    enrich_listings_with_dist_info_with_mirror(client, paths, listings, None).await;
}

/// Same as [`enrich_listings_with_dist_info`], with a GitHub mirror to fall
/// back to when the direct dist index request finally fails.
pub async fn enrich_listings_with_dist_info_with_mirror(
    client: &Client,
    paths: &PluginPaths,
    listings: &mut [MarketPluginListing],
    mirror: Option<&str>,
) {
    // Packages outside the official community scope cannot come from dist;
    // mark them unavailable without downloading the index.
    for listing in listings.iter_mut() {
        if listing.unverified {
            continue;
        }
        if listing.npm_published == Some(false)
            && !listing.installed
            && !dist::is_dist_package(&listing.package)
        {
            listing.dist_published = Some(false);
        }
    }

    let has_candidates = listings.iter().any(|listing| {
        !listing.unverified
            && listing.npm_published == Some(false)
            && !listing.installed
            && dist::is_dist_package(&listing.package)
    });
    if !has_candidates {
        return;
    }

    let loaded = match dist::load_index_with_mirror(client, paths, mirror).await {
        Ok(loaded) => loaded,
        Err(error) => {
            log::warn!("Failed to load the Magpie dist index: {error}");
            return;
        }
    };

    apply_dist_index(listings, &loaded.index, loaded.stale);
}

/// Apply a dist index to the npm-missing community listings. When `stale` is
/// true a miss is inconclusive (the package may be newer than the cache), so
/// `dist_published` stays `None` and the listing remains visible.
fn apply_dist_index(listings: &mut [MarketPluginListing], index: &dist::DistIndex, stale: bool) {
    for listing in listings.iter_mut() {
        if listing.unverified
            || listing.npm_published != Some(false)
            || listing.installed
            || !dist::is_dist_package(&listing.package)
        {
            continue;
        }
        if index.packages.contains_key(&listing.package) {
            listing.dist_published = Some(true);
            let has_version = listing
                .latest_version
                .as_deref()
                .is_some_and(|version| !version.is_empty());
            if !has_version {
                listing.latest_version = index.latest_version(&listing.package);
            }
        } else if !stale {
            listing.dist_published = Some(false);
        }
    }
}

async fn fetch_npm_info(
    client: &Client,
    registry: &str,
    package: &str,
) -> Result<Option<NpmPackageInfo>, String> {
    let path = npm_package_url_path(package);
    let latest_url = format!("{registry}/{path}/latest");
    let downloads_url = format!("{NPM_DOWNLOADS_BASE_URL}/downloads/point/last-week/{path}");

    let latest = client
        .get(&latest_url)
        .timeout(Duration::from_secs(NPM_REQUEST_TIMEOUT_SECS))
        .send();
    let downloads = client
        .get(&downloads_url)
        .timeout(Duration::from_secs(NPM_REQUEST_TIMEOUT_SECS))
        .send();
    let (latest, downloads) = tokio::join!(latest, downloads);

    let latest = latest.map_err(|error| {
        format!(
            "npm registry request for {package} failed: {}",
            dist::format_reqwest_error(&error.without_url())
        )
    })?;
    let status = latest.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("npm registry answered {status} for {package}"));
    }
    let value = latest.json::<Value>().await.map_err(|error| {
        format!(
            "npm returned invalid JSON for {package}: {}",
            dist::format_reqwest_error(&error.without_url())
        )
    })?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if version.is_empty() {
        return Err(format!("npm has no version for {package}"));
    }

    let mut info = NpmPackageInfo {
        version,
        description: value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        homepage: value
            .get("homepage")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        license: value
            .get("license")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        repository: value
            .get("repository")
            .map(repository_url)
            .unwrap_or_default(),
        weekly_downloads: 0,
    };
    if let Ok(response) = downloads {
        if response.status().is_success() {
            if let Ok(value) = response.json::<Value>().await {
                info.weekly_downloads = value
                    .get("downloads")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
            }
        }
    }
    Ok(Some(info))
}

/// Lightweight `/latest` lookup for the updater: exactly one registry GET and
/// no Bun involvement. Errors are surfaced so the caller can mark the item as
/// failed instead of silently reporting "up to date".
pub(super) async fn fetch_npm_latest_version(
    client: &Client,
    registry: &str,
    package: &str,
) -> Result<String, String> {
    let path = npm_package_url_path(package);
    let latest_url = format!("{}/{path}/latest", registry.trim_end_matches('/'));
    let response = client
        .get(&latest_url)
        .timeout(Duration::from_secs(NPM_REQUEST_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|error| {
            format!(
                "npm registry request for {package} failed: {}",
                dist::format_reqwest_error(&error.without_url())
            )
        })?;
    if !response.status().is_success() {
        return Err(format!(
            "npm registry returned HTTP {} for {package}",
            response.status()
        ));
    }
    let value: Value = response.json().await.map_err(|error| {
        format!(
            "npm registry returned invalid JSON for {package}: {}",
            dist::format_reqwest_error(&error.without_url())
        )
    })?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if version.is_empty() {
        return Err(format!("npm registry returned no version for {package}"));
    }
    Ok(version.to_string())
}

/// Normalize `repository` (string or `{ "url": ... }`) into a web URL.
fn repository_url(value: &Value) -> String {
    let raw = match value {
        Value::String(value) => value.clone(),
        Value::Object(object) => object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => return String::new(),
    };
    let mut url = raw.trim().to_string();
    url = url.strip_prefix("git+").unwrap_or(&url).to_string();
    url = url.strip_suffix(".git").unwrap_or(&url).to_string();
    url = url.replacen("git://", "https://", 1);
    url = url.replacen("ssh://git@", "https://", 1);
    if let Some(rest) = url.strip_prefix("github:") {
        url = format!("https://github.com/{rest}");
    } else if !url.contains("://") && url.matches('/').count() == 1 {
        url = format!("https://github.com/{url}");
    }
    if url.starts_with("https://") {
        url
    } else {
        String::new()
    }
}

fn npm_package_url_path(package: &str) -> String {
    let mut encoded = String::new();
    for byte in package.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'@' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

// ---- npm search -------------------------------------------------------------

/// Search npm for plugin packages. Results carry npm's own metadata; the
/// caller merges them with installed state and the registry listings.
pub async fn search_npm(
    client: &Client,
    registry: &str,
    query: &str,
) -> Result<Vec<MarketPluginListing>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }

    let base = registry.trim_end_matches('/');
    let mut url = url::Url::parse(&format!("{base}/-/v1/search"))
        .map_err(|error| format!("Invalid npm registry URL '{registry}': {error}"))?;
    url.query_pairs_mut()
        .append_pair("text", query)
        .append_pair("size", &NPM_SEARCH_PAGE_SIZE.to_string());

    let response = client
        .get(url)
        .timeout(Duration::from_secs(NPM_SEARCH_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|error| {
            format!(
                "npm search failed: {}",
                dist::format_reqwest_error(&error.without_url())
            )
        })?;
    if !response.status().is_success() {
        return Err(format!("npm search returned HTTP {}", response.status()));
    }
    let value: Value = response.json().await.map_err(|error| {
        format!(
            "npm search returned invalid JSON: {}",
            dist::format_reqwest_error(&error.without_url())
        )
    })?;

    let mut results = Vec::new();
    for object in value
        .get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(package) = object.get("package") else {
            continue;
        };
        let name = package
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !is_valid_package_name(name) {
            continue;
        }
        let keywords: Vec<String> = package
            .get("keywords")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let is_middleware = name.to_ascii_lowercase().contains("middleware")
            || keywords
                .iter()
                .any(|keyword| keyword.to_ascii_lowercase().contains("middleware"));

        results.push(MarketPluginListing {
            package: name.to_string(),
            name: name.to_string(),
            community: name.starts_with("@magpie-community/")
                || keywords.iter().any(|keyword| keyword == "magpie-plugin"),
            kind: if is_middleware {
                "middleware".to_string()
            } else {
                String::new()
            },
            latest_version: package
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string),
            description: package
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            license: package
                .get("license")
                .and_then(Value::as_str)
                .map(str::to_string),
            homepage: package
                .pointer("/links/homepage")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            repository: package
                .pointer("/links/repository")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            weekly_downloads: object.pointer("/downloads/weekly").and_then(Value::as_u64),
            ..MarketPluginListing::default()
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::dist::test_http_server::{self, TestReply};
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn installed(package: &str, version: &str) -> InstalledPluginRecord {
        InstalledPluginRecord {
            package_name: package.to_string(),
            version: version.to_string(),
            ..InstalledPluginRecord::default()
        }
    }

    #[test]
    fn parses_the_built_in_snapshot() {
        let listings = fallback_market_listings();
        assert!(!listings.is_empty());
        assert!(listings
            .iter()
            .any(|listing| listing.package == "@magpie-community/opencode-zen-free-auth"));
    }

    #[test]
    fn parses_registry_and_skips_invalid_packages() {
        let body = br#"{
            "version": 1,
            "plugins": [
                { "package": "@scope/demo", "name": "Demo", "kind": "middleware", "summary": { "en": "hi" } },
                { "package": "Not A Package", "name": "Broken" },
                { "package": "plain", "name": "" }
            ]
        }"#;
        let listings = parse_registry(body).unwrap();
        assert_eq!(listings.len(), 2);
        assert_eq!(listings[0].name, "Demo");
        assert_eq!(
            listings[1].name, "plain",
            "a missing name defaults to the package"
        );
    }

    #[test]
    fn rejects_a_registry_without_a_plugins_array() {
        let error = parse_registry(br#"{"version":1}"#).unwrap_err();
        assert!(error.contains("missing field"), "{error}");
    }

    #[test]
    fn rejects_a_registry_over_the_size_limit() {
        let oversized = vec![b' '; MAX_REGISTRY_BYTES + 1];
        let error = parse_registry(&oversized).unwrap_err();
        assert!(
            error.contains("limit") || error.contains("larger"),
            "{error}"
        );
    }

    #[test]
    fn rejects_a_registry_with_no_valid_plugins() {
        let error = parse_registry(br#"{"plugins":[{"package":"!!!"}]}"#).unwrap_err();
        assert!(error.contains("no valid plugins"), "{error}");
    }

    #[test]
    fn normalizes_github_sources_and_rejects_other_schemes() {
        assert_eq!(
            normalize_market_url("github:owner/repo").unwrap(),
            "https://raw.githubusercontent.com/owner/repo/main/registry.json"
        );
        assert_eq!(
            normalize_market_url("https://example.com/registry.json").unwrap(),
            "https://example.com/registry.json"
        );
        assert!(normalize_market_url("github:owner").is_err());
        assert!(normalize_market_url("ftp://example.com/list.json").is_err());
        assert!(normalize_market_url("not a url").is_err());
    }

    #[test]
    fn builtin_market_falls_back_to_the_embedded_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let source = MarketSourceRecord {
            id: BUILTIN_MARKET_ID.to_string(),
            name: BUILTIN_MARKET_NAME.to_string(),
            url: BUILTIN_MARKET_URL.to_string(),
            enabled: true,
            builtin: true,
            ..MarketSourceRecord::default()
        };

        let outcome = offline_fallback(&paths, &source, "network down".to_string());
        assert!(outcome.from_fallback);
        assert_eq!(outcome.last_error.as_deref(), Some("network down"));
        assert!(!outcome.listings.is_empty());
    }

    #[test]
    fn shared_local_market_metadata_reuses_the_index_until_cache_files_change() {
        let _cache_guard = lock_local_metadata_cache_for_test();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        assert!(local_market_metadata_fingerprint(&paths).is_empty());

        let first = local_market_metadata_shared(&paths);
        assert!(first.contains_key("@magpie-community/opencode-zen-free-auth"));
        let second = local_market_metadata_shared(&paths);
        assert!(
            Arc::ptr_eq(&first, &second),
            "unchanged cache files must reuse the same cached index"
        );

        write_market_cache(
            &paths,
            "test-market",
            &[MarketListing {
                package: "cached-provider".to_string(),
                name: "Cached".to_string(),
                icon: "cached-icon".to_string(),
                providers: vec!["cached-api".to_string()],
                summary: BTreeMap::from([("en".to_string(), "From cache".to_string())]),
                ..MarketListing::default()
            }],
        )
        .unwrap();
        let added = local_market_metadata_shared(&paths);
        assert!(!Arc::ptr_eq(&first, &added));
        assert_eq!(added["cached-provider"].icon, "cached-icon");

        // Rewriting the cache with longer content changes the fingerprint even
        // on filesystems with coarse mtime resolution.
        write_market_cache(
            &paths,
            "test-market",
            &[MarketListing {
                package: "cached-provider".to_string(),
                name: "Cached Updated".to_string(),
                icon: "cached-icon-v2".to_string(),
                providers: vec!["cached-api".to_string()],
                summary: BTreeMap::from([("en".to_string(), "Updated summary".to_string())]),
                ..MarketListing::default()
            }],
        )
        .unwrap();
        let modified = local_market_metadata_shared(&paths);
        assert!(!Arc::ptr_eq(&added, &modified));
        assert_eq!(modified["cached-provider"].icon, "cached-icon-v2");
    }

    #[test]
    fn market_cache_is_stale_after_six_hours_or_without_a_timestamp() {
        let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
        let source_with_sync = |last_synced_at: Option<&str>| MarketSourceRecord {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            url: "https://example.com/registry.json".to_string(),
            enabled: true,
            last_synced_at: last_synced_at.map(str::to_string),
            ..MarketSourceRecord::default()
        };
        assert_eq!(MARKET_CACHE_TTL_SECS, 6 * 3600);

        for missing_or_invalid in [None, Some(""), Some("   "), Some("not-a-date")] {
            assert!(
                is_market_cache_stale(&source_with_sync(missing_or_invalid), now),
                "{missing_or_invalid:?}"
            );
        }

        let fresh = (now - chrono::Duration::seconds(MARKET_CACHE_TTL_SECS - 1)).to_rfc3339();
        assert!(!is_market_cache_stale(&source_with_sync(Some(&fresh)), now));
        let padded = format!("  {fresh}  ");
        assert!(!is_market_cache_stale(&source_with_sync(Some(&padded)), now));

        let exact_boundary = (now - chrono::Duration::seconds(MARKET_CACHE_TTL_SECS)).to_rfc3339();
        assert!(is_market_cache_stale(
            &source_with_sync(Some(&exact_boundary)),
            now
        ));
        let older = (now - chrono::Duration::hours(7)).to_rfc3339();
        assert!(is_market_cache_stale(&source_with_sync(Some(&older)), now));

        // A timestamp with a non-UTC offset is compared as the same instant.
        assert!(!is_market_cache_stale(
            &source_with_sync(Some("2026-12-24T19:00:00+08:00")),
            now
        ));
        let future = (now + chrono::Duration::hours(1)).to_rfc3339();
        assert!(!is_market_cache_stale(&source_with_sync(Some(&future)), now));
    }

    #[test]
    fn custom_market_falls_back_to_its_last_cache_or_nothing() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let source = MarketSourceRecord {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            url: "https://example.com/registry.json".to_string(),
            enabled: true,
            ..MarketSourceRecord::default()
        };

        let empty = offline_fallback(&paths, &source, "down".to_string());
        assert!(empty.listings.is_empty());
        assert!(!empty.from_fallback);
        assert_eq!(empty.last_error.as_deref(), Some("down"));

        write_market_cache(
            &paths,
            "custom",
            &[MarketListing {
                package: "cached".to_string(),
                name: "Cached".to_string(),
                ..MarketListing::default()
            }],
        )
        .unwrap();
        let cached = offline_fallback(&paths, &source, "down".to_string());
        assert_eq!(cached.listings.len(), 1);
        assert_eq!(cached.listings[0].package, "cached");
        assert!(!cached.from_fallback);
        assert_eq!(cached.last_error.as_deref(), Some("down"));
    }

    #[test]
    fn merges_duplicate_packages_and_marks_installed_state() {
        let first = vec![
            MarketListing {
                package: "shared".to_string(),
                name: "Shared".to_string(),
                ..MarketListing::default()
            },
            MarketListing {
                package: "only-a".to_string(),
                name: "Only A".to_string(),
                ..MarketListing::default()
            },
        ];
        let second = vec![MarketListing {
            package: "shared".to_string(),
            name: "Shared (other)".to_string(),
            ..MarketListing::default()
        }];

        let mut installed_map = HashMap::new();
        installed_map.insert("shared".to_string(), installed("shared", "2.0.0"));

        let merged = merge_market_listings(
            &[
                ("market-a".to_string(), first),
                ("market-b".to_string(), second),
            ],
            &installed_map,
        );

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].package, "shared");
        assert_eq!(merged[0].name, "Shared", "first sighting wins");
        assert_eq!(merged[0].market_ids, vec!["market-a", "market-b"]);
        assert!(merged[0].installed);
        assert_eq!(merged[0].installed_version.as_deref(), Some("2.0.0"));
        assert_eq!(merged[1].market_ids, vec!["market-a"]);
        assert!(!merged[1].installed);
    }

    #[test]
    fn tagged_catalog_accepts_privacy_and_tools_kinds() {
        let catalog = json!({
            "version": 1,
            "generated": "2026-12-19T00:00:00Z",
            "plugins": [
                {
                    "spec": "github:acme/privacy-pack",
                    "repo": "acme/privacy-pack",
                    "package": "magpie-privacy-cn",
                    "kind": "privacy",
                    "name": "Privacy Pack",
                    "stars": 20
                },
                {
                    "spec": "github:acme/tools-pack",
                    "repo": "acme/tools-pack",
                    "package": "@magpie-community/tools-calc",
                    "kind": "tools",
                    "name": "Tools Calc",
                    "stars": 10
                },
                {
                    "spec": "github:acme/weird",
                    "repo": "acme/weird",
                    "package": "weird-kind",
                    "kind": "extension",
                    "name": "Weird Kind",
                    "stars": 99
                }
            ]
        });

        let listings =
            parse_tagged_catalog(&serde_json::to_vec(&catalog).unwrap()).unwrap();
        assert_eq!(
            listings
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["magpie-privacy-cn", "@magpie-community/tools-calc"]
        );
        assert_eq!(listings[0].kind, "privacy");
        assert_eq!(listings[1].kind, "tools");

        let merged: Vec<MarketPluginListing> = listings
            .into_iter()
            .map(|listing| MarketPluginListing {
                kind: listing.kind,
                package: listing.package,
                name: listing.name,
                ..MarketPluginListing::default()
            })
            .collect();
        assert_eq!(
            filter_market_listings(merged.clone(), None, Some("privacy"))
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["magpie-privacy-cn"]
        );
        assert_eq!(
            filter_market_listings(merged.clone(), None, Some("extension"))
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["magpie-privacy-cn"]
        );
        assert_eq!(
            filter_market_listings(merged.clone(), None, Some("tools"))
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["@magpie-community/tools-calc"]
        );
        // A tools package is a host module, so the provider filter includes it.
        assert_eq!(
            filter_market_listings(merged, None, Some("provider"))
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["@magpie-community/tools-calc"]
        );
    }


    #[test]
    fn community_short_names_match_package_shown_replaces_and_providers() {
        let listings = vec![
            MarketListing {
                package: "@magpie-community/middleware-think-tags".to_string(),
                name: "Think Tags".to_string(),
                install_spec: Some("github:acme/think-tags".to_string()),
                providers: vec!["think".to_string()],
                replaces: "think-sub".to_string(),
                ..MarketListing::default()
            },
            MarketListing {
                package: "@magpie-community/tools-calc".to_string(),
                name: "Calc".to_string(),
                ..MarketListing::default()
            },
        ];
        for name in [
            "think-tags",
            "THINK-TAGS",
            "middleware-think-tags",
            "@magpie-community/middleware-think-tags",
            "Think Tags",
            "thinktags",
            "think tags",
            "think-sub",
            "think",
        ] {
            assert_eq!(
                resolve_community_listing_spec(&listings, name).unwrap().as_deref(),
                Some("github:acme/think-tags"),
                "{name}"
            );
        }
        assert_eq!(
            resolve_community_listing_spec(&listings, "calc").unwrap().as_deref(),
            Some("@magpie-community/tools-calc")
        );
        assert!(resolve_community_listing_spec(&listings, "Calc").is_ok());
        assert_eq!(
            resolve_community_listing_spec(&listings, "ordinary-package").unwrap(),
            None
        );
        assert_eq!(resolve_community_listing_spec(&listings, "  ").unwrap(), None);

        let ambiguous = vec![
            MarketListing {
                package: "alpha-work".to_string(),
                name: "Work Buddy".to_string(),
                ..MarketListing::default()
            },
            MarketListing {
                package: "beta-work".to_string(),
                name: "Work Buddy".to_string(),
                ..MarketListing::default()
            },
        ];
        let error = resolve_community_listing_spec(&ambiguous, "work buddy").unwrap_err();
        assert!(error.contains("alpha-work") && error.contains("beta-work"), "{error}");
    }

    #[test]
    fn privacy_listing_kind_maps_to_extension_and_filters_with_extensions() {
        let listings = vec![
            MarketPluginListing {
                package: "privacy-one".to_string(),
                name: "Privacy One".to_string(),
                kind: "privacy".to_string(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "extension-one".to_string(),
                name: "Extension One".to_string(),
                kind: "extension".to_string(),
                ..MarketPluginListing::default()
            },
        ];

        assert_eq!(
            PluginKind::from_listing_kind("privacy"),
            PluginKind::Extension
        );
        let extensions = filter_market_listings(listings.clone(), None, Some("extension"));
        assert_eq!(
            extensions
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["privacy-one", "extension-one"]
        );
        let privacy = filter_market_listings(listings, None, Some("privacy"));
        assert_eq!(privacy.len(), 1);
        assert_eq!(privacy[0].package, "privacy-one");
    }

    #[test]
    fn filters_by_search_text_and_kind() {
        let listings = vec![
            MarketPluginListing {
                package: "middleware-one".to_string(),
                name: "Middleware One".to_string(),
                kind: "middleware".to_string(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "provider-one".to_string(),
                name: "Provider One".to_string(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "extension-one".to_string(),
                name: "Extension One".to_string(),
                kind: "extension".to_string(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "legacy-reader".to_string(),
                name: "Legacy Reader".to_string(),
                kind: "reader".to_string(),
                ..MarketPluginListing::default()
            },
        ];

        let middleware = filter_market_listings(listings.clone(), None, Some("middleware"));
        assert_eq!(middleware.len(), 1);
        assert_eq!(middleware[0].package, "middleware-one");

        let providers = filter_market_listings(listings.clone(), None, Some("provider"));
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].package, "provider-one");

        let extensions = filter_market_listings(listings.clone(), None, Some("extension"));
        assert_eq!(extensions.len(), 1);
        assert_eq!(extensions[0].package, "extension-one");

        let searched = filter_market_listings(listings, Some("PROVIDER"), None);
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].package, "provider-one");
    }

    #[test]
    fn npm_missing_cache_entry_marks_listing_unpublished() {
        let mut cache = NpmInfoCache::default();
        cache.packages.insert(
            "@scope/missing".to_string(),
            NpmCacheEntry {
                fetched_at: 1,
                missing: true,
                info: NpmPackageInfo::default(),
            },
        );
        let mut listing = MarketPluginListing {
            package: "@scope/missing".to_string(),
            ..MarketPluginListing::default()
        };

        apply_cached_npm_info(&mut listing, &cache);

        assert_eq!(listing.npm_published, Some(false));
        assert_eq!(listing.latest_version, None);
    }

    #[test]
    fn successful_cache_entry_marks_listing_published() {
        let mut cache = NpmInfoCache::default();
        cache.packages.insert(
            "published".to_string(),
            NpmCacheEntry {
                fetched_at: 1,
                missing: false,
                info: NpmPackageInfo {
                    version: "1.2.3".to_string(),
                    ..NpmPackageInfo::default()
                },
            },
        );
        let mut listing = MarketPluginListing {
            package: "published".to_string(),
            ..MarketPluginListing::default()
        };

        apply_cached_npm_info(&mut listing, &cache);

        assert_eq!(listing.npm_published, Some(true));
        assert_eq!(listing.latest_version.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn hide_unpublished_listings_keeps_installed_dist_and_unknown_rows() {
        let mut listings = vec![
            MarketPluginListing {
                package: "missing".to_string(),
                npm_published: Some(false),
                dist_published: Some(false),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "dist-only".to_string(),
                npm_published: Some(false),
                dist_published: Some(true),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "dist-unknown".to_string(),
                npm_published: Some(false),
                dist_published: None,
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "missing-installed".to_string(),
                installed: true,
                npm_published: Some(false),
                dist_published: Some(false),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "unknown".to_string(),
                npm_published: None,
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "published".to_string(),
                npm_published: Some(true),
                ..MarketPluginListing::default()
            },
        ];

        hide_unpublished_listings(&mut listings);

        let packages = listings
            .iter()
            .map(|listing| listing.package.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            packages,
            vec![
                "dist-only",
                "dist-unknown",
                "missing-installed",
                "unknown",
                "published"
            ]
        );
    }

    #[tokio::test]
    async fn dist_enrichment_uses_the_cached_index_for_npm_missing_rows_only() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let cache_path = paths.dist_index_cache_path();
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cache_path,
            json!({
                "fetched_at": chrono::Utc::now().timestamp(),
                "index": {
                    "version": 1,
                    "packages": {
                        "@magpie-community/page-day-card": {
                            "versions": {
                                "0.3.5": {
                                    "file": "tgz/magpie-community-page-day-card-0.3.5.tgz",
                                    "integrity": "sha512-AAAA"
                                }
                            }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let client = Client::new();
        let mut listings = vec![
            MarketPluginListing {
                package: "@magpie-community/page-day-card".to_string(),
                npm_published: Some(false),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "@magpie-community/not-published".to_string(),
                npm_published: Some(false),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "@magpie-community/npm-published".to_string(),
                npm_published: Some(true),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "@magpie-community/installed-missing".to_string(),
                npm_published: Some(false),
                installed: true,
                ..MarketPluginListing::default()
            },
        ];

        enrich_listings_with_dist_info(&client, &paths, &mut listings).await;

        assert_eq!(listings[0].dist_published, Some(true));
        assert_eq!(listings[0].latest_version.as_deref(), Some("0.3.5"));
        assert_eq!(listings[1].dist_published, Some(false));
        assert_eq!(listings[2].dist_published, None);
        assert_eq!(listings[3].dist_published, None);
    }

    #[test]
    fn stale_dist_index_does_not_hide_new_packages() {
        let index: dist::DistIndex = serde_json::from_value(json!({
            "packages": {
                "@magpie-community/known": {
                    "versions": {
                        "1.0.0": { "file": "tgz/known-1.0.0.tgz", "integrity": "sha512-AAAA" }
                    }
                }
            }
        }))
        .unwrap();
        let mut listings = vec![
            MarketPluginListing {
                package: "@magpie-community/known".to_string(),
                npm_published: Some(false),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "@magpie-community/new".to_string(),
                npm_published: Some(false),
                ..MarketPluginListing::default()
            },
        ];

        apply_dist_index(&mut listings, &index, true);
        assert_eq!(listings[0].dist_published, Some(true));
        assert_eq!(listings[1].dist_published, None);

        apply_dist_index(&mut listings, &index, false);
        assert_eq!(listings[1].dist_published, Some(false));
    }

    #[tokio::test]
    async fn third_party_missing_packages_are_marked_unavailable_without_the_index() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let client = Client::new();
        let mut listings = vec![MarketPluginListing {
            package: "third-party".to_string(),
            npm_published: Some(false),
            ..MarketPluginListing::default()
        }];

        enrich_listings_with_dist_info(&client, &paths, &mut listings).await;

        assert_eq!(listings[0].dist_published, Some(false));
    }

    #[test]
    fn old_npm_cache_entries_default_to_known() {
        let cache: NpmInfoCache = serde_json::from_value(json!({
            "packages": {
                "old": {
                    "fetched_at": 1,
                    "info": { "version": "2.0.0" }
                }
            }
        }))
        .unwrap();

        let entry = cache.packages.get("old").expect("old cache entry");
        assert!(!entry.missing);
        assert_eq!(entry.info.version, "2.0.0");
    }

    #[test]
    fn npm_package_paths_keep_the_scope_and_escape_the_slash() {
        assert_eq!(npm_package_url_path("plain"), "plain");
        assert_eq!(npm_package_url_path("@scope/pkg"), "@scope%2Fpkg");
        assert_eq!(
            npm_package_url_path("@scope/pkg name"),
            "@scope%2Fpkg%20name"
        );
    }

    #[test]
    fn repository_urls_are_normalized() {
        assert_eq!(
            repository_url(&json!({ "url": "git+https://github.com/o/r.git" })),
            "https://github.com/o/r"
        );
        assert_eq!(
            repository_url(&json!("owner/repo")),
            "https://github.com/owner/repo"
        );
        assert_eq!(repository_url(&json!({ "url": "ftp://nope" })), "");
    }

    const TEST_REGISTRY_JSON: &str =
        r#"{"version":1,"plugins":[{"package":"@scope/demo","name":"Demo"}]}"#;

    fn test_client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn fetch_registry_with_mirror_leaves_non_github_sources_alone() {
        let direct = test_http_server::start(vec![TestReply::Body(
            TEST_REGISTRY_JSON.as_bytes().to_vec(),
        )])
        .await;
        let mirror = test_http_server::start(vec![TestReply::Status(500)]).await;
        let url = format!("{}/registry.json", direct.base_url);

        let listings = fetch_registry_with_mirror(&test_client(), &url, Some(&mirror.base_url))
            .await
            .unwrap();

        assert_eq!(listings.len(), 1);
        assert_eq!(direct.hits(), 1);
        assert_eq!(mirror.hits(), 0);
        direct.abort();
        mirror.abort();
    }

    #[test]
    fn only_github_registry_hosts_use_the_mirror() {
        assert!(is_github_registry_url(
            "https://raw.githubusercontent.com/o/r/main/registry.json"
        ));
        assert!(is_github_registry_url("https://github.com/o/r"));
        assert!(!is_github_registry_url("https://example.com/registry.json"));
        assert!(!is_github_registry_url(
            "https://raw.githubusercontent.com.evil.example/x"
        ));

        let mirror = Some("https://ghfast.top");
        assert_eq!(
            github_registry_mirror("https://github.com/o/r", mirror),
            Some("https://ghfast.top".to_string())
        );
        assert_eq!(
            github_registry_mirror("https://example.com/registry.json", mirror),
            None
        );
        assert_eq!(
            github_registry_mirror("https://github.com/o/r", Some("ftp://bad")),
            None
        );
    }

    #[tokio::test]
    async fn fetch_registry_falls_back_for_github_sources() {
        let direct = test_http_server::start(vec![
            TestReply::Status(503),
            TestReply::Status(503),
            TestReply::Status(503),
        ])
        .await;
        let mirror = test_http_server::start(vec![TestReply::Body(
            TEST_REGISTRY_JSON.as_bytes().to_vec(),
        )])
        .await;
        let client = Client::builder()
            .no_proxy()
            .resolve("github.com", direct.address)
            .build()
            .unwrap();
        let url = format!("http://github.com:{}/registry.json", direct.address.port());

        // The public wrapper only rewrites GitHub hosts; this test exercises
        // the fallback itself with a validated local mirror, because the
        // production mirror validator requires https.
        let listings = fetch_registry_from(
            &client,
            &url,
            Some(&mirror.base_url),
            &[Duration::ZERO, Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(listings.len(), 1);
        assert_eq!(direct.hits(), 3);
        assert_eq!(mirror.hits(), 1);
        direct.abort();
        mirror.abort();
    }

    #[test]
    fn parses_tagged_catalog_entries_and_skips_invalid_ones() {
        let catalog = json!({
            "version": 1,
            "generated": "2026-12-19T00:00:00Z",
            "plugins": [
                {
                    "spec": "github:acme/alpha",
                    "repo": "acme/alpha",
                    "url": "https://github.com/acme/alpha",
                    "owner": "acme",
                    "description": "  Alpha description  ",
                    "stars": 10,
                    "license": "MIT",
                    "pkgLicense": "Apache-2.0",
                    "pushed": "2026-12-01T00:00:00Z",
                    "package": "alpha-plugin",
                    "version": "1.2.3",
                    "kind": "provider",
                    "icon": "",
                    "name": "Alpha",
                    "summary": { "en": " Alpha summary ", "": "empty key", "zh": "   " }
                },
                {
                    "spec": "beta-plugin",
                    "repo": "acme/beta",
                    "url": "https://example.com/beta",
                    "owner": " acme ",
                    "description": "   ",
                    "stars": 50,
                    "license": "",
                    "pkgLicense": " BSD-3-Clause ",
                    "pushed": "",
                    "package": "beta-plugin",
                    "version": "",
                    "kind": "",
                    "icon": "data:image/png;base64,AAAA",
                    "name": "   ",
                    "summary": {}
                },
                {
                    "spec": "github:acme/gamma",
                    "repo": "acme/gamma",
                    "url": "",
                    "owner": "acme",
                    "stars": 10,
                    "license": "Apache-2.0",
                    "pkgLicense": "MIT",
                    "package": "gamma-plugin",
                    "version": "0.1.0",
                    "kind": "hooks",
                    "icon": "https://example.com/gamma.png",
                    "name": "Gamma"
                },
                {
                    "spec": "github:acme/big-icon",
                    "repo": "acme/big-icon",
                    "url": "https://github.com/acme/big-icon",
                    "owner": "acme",
                    "stars": 5,
                    "package": "big-icon",
                    "kind": "page",
                    "icon": format!("data:image/png;base64,{}", "A".repeat(MAX_INLINE_ICON_BYTES)),
                    "name": "Big Icon"
                },
                {
                    "spec": "github:acme/long-url",
                    "repo": "acme/long-url",
                    "url": "https://github.com/acme/long-url",
                    "stars": 4,
                    "package": "long-url",
                    "kind": "agent",
                    "icon": format!("https://example.com/{}", "a".repeat(2050)),
                    "name": "Long URL"
                },
                {
                    "spec": "github:other/evil",
                    "repo": "acme/evil",
                    "stars": 999,
                    "package": "evil-plugin",
                    "kind": "provider",
                    "name": "Evil Spec"
                },
                {
                    "spec": "github:acme/weird",
                    "repo": "acme/weird",
                    "stars": 999,
                    "package": "weird-kind",
                    "kind": "extension",
                    "name": "Weird Kind"
                },
                {
                    "spec": "github:acme/notvalid",
                    "repo": "acme/notvalid",
                    "stars": 999,
                    "package": "Not Valid",
                    "kind": "provider",
                    "name": "Invalid Package"
                },
                {
                    "spec": "github:acme/noslash",
                    "repo": "noslash",
                    "stars": 999,
                    "package": "no-slash",
                    "kind": "provider",
                    "name": "Invalid Repo"
                }
            ]
        });

        let listings =
            parse_tagged_catalog(&serde_json::to_vec(&catalog).unwrap()).unwrap();
        assert_eq!(
            listings
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec![
                "beta-plugin",
                "alpha-plugin",
                "gamma-plugin",
                "big-icon",
                "long-url"
            ],
            "sorted by stars descending, then package ascending"
        );

        let alpha = &listings[1];
        assert_eq!(alpha.name, "Alpha");
        assert_eq!(alpha.icon, "");
        assert!(!alpha.community);
        assert!(alpha.unverified);
        assert_eq!(alpha.install_spec.as_deref(), Some("github:acme/alpha"));
        assert_eq!(alpha.description.as_deref(), Some("Alpha description"));
        assert_eq!(alpha.version.as_deref(), Some("1.2.3"));
        assert_eq!(alpha.repository.as_deref(), Some("https://github.com/acme/alpha"));
        assert_eq!(alpha.license.as_deref(), Some("MIT"));
        assert_eq!(alpha.owner.as_deref(), Some("acme"));
        assert_eq!(alpha.stars, Some(10));
        assert_eq!(alpha.pushed_at.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(alpha.kind, "provider");
        assert_eq!(
            alpha.summary,
            BTreeMap::from([("en".to_string(), "Alpha summary".to_string())])
        );

        let beta = &listings[0];
        assert_eq!(beta.name, "beta-plugin", "missing name falls back to package");
        assert_eq!(beta.icon, "data:image/png;base64,AAAA");
        assert_eq!(beta.install_spec.as_deref(), Some("beta-plugin"));
        assert!(beta.description.is_none());
        assert!(beta.version.is_none());
        assert_eq!(beta.repository.as_deref(), Some("https://github.com/acme/beta"));
        assert_eq!(
            beta.license.as_deref(),
            Some("BSD-3-Clause"),
            "pkgLicense is the fallback license"
        );
        assert_eq!(beta.owner.as_deref(), Some("acme"));
        assert_eq!(beta.stars, Some(50));
        assert!(beta.pushed_at.is_none());
        assert_eq!(beta.kind, "");
        assert!(beta.summary.is_empty());

        let gamma = &listings[2];
        assert_eq!(gamma.icon, "https://example.com/gamma.png");
        assert_eq!(gamma.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(gamma.repository.as_deref(), Some("https://github.com/acme/gamma"));
        assert_eq!(gamma.kind, "hooks");
        assert!(gamma.unverified);

        let big_icon = &listings[3];
        assert_eq!(big_icon.icon, "", ">16 KiB inline icons are dropped");
        let long_url = &listings[4];
        assert_eq!(long_url.icon, "", "https URLs over 2048 bytes are dropped");
        assert_eq!(long_url.kind, "agent");
    }

    #[test]
    fn tagged_catalog_rejects_unsupported_version_and_empty_catalogs() {
        let valid_entry = json!({
            "spec": "github:acme/valid",
            "repo": "acme/valid",
            "package": "valid-plugin",
            "kind": "provider"
        });

        let unsupported = json!({ "version": 2, "plugins": [valid_entry.clone()] });
        let error = parse_tagged_catalog(&serde_json::to_vec(&unsupported).unwrap()).unwrap_err();
        assert!(error.contains("version"), "{error}");

        let error = parse_tagged_catalog(br#"{"version":1,"generated":"","plugins":[]}"#)
            .unwrap_err();
        assert!(error.contains("no valid plugins"), "{error}");

        let all_invalid = json!({
            "version": 1,
            "plugins": [{
                "spec": "github:acme/x",
                "repo": "acme/x",
                "package": "x",
                "kind": "unknown"
            }]
        });
        assert!(parse_tagged_catalog(&serde_json::to_vec(&all_invalid).unwrap()).is_err());

        let oversized = vec![b' '; MAX_TAGGED_CATALOG_BYTES + 1];
        let error = parse_tagged_catalog(&oversized).unwrap_err();
        assert!(error.contains("limit"), "{error}");
    }

    #[test]
    fn merge_prefers_official_over_discover_and_matches_installed_by_spec() {
        let official = vec![MarketListing {
            package: "shared-plugin".to_string(),
            name: "Official Shared".to_string(),
            community: true,
            unverified: false,
            ..MarketListing::default()
        }];
        let discover = vec![
            MarketListing {
                package: "shared-plugin".to_string(),
                name: "Discovered Shared".to_string(),
                community: false,
                unverified: true,
                install_spec: Some("github:acme/shared-plugin".to_string()),
                owner: Some("acme".to_string()),
                repository: Some("https://github.com/acme/shared-plugin".to_string()),
                stars: Some(99),
                ..MarketListing::default()
            },
            MarketListing {
                package: "discover-only".to_string(),
                name: "Discover Only".to_string(),
                community: false,
                unverified: true,
                install_spec: Some("github:acme/only".to_string()),
                owner: Some("acme".to_string()),
                stars: Some(7),
                ..MarketListing::default()
            },
        ];

        let mut installed_map = HashMap::new();
        installed_map.insert("shared-plugin".to_string(), installed("shared-plugin", "2.0.0"));
        // Installed from GitHub under a different package name; only `spec`
        // links it back to the catalog entry.
        installed_map.insert(
            "different-name".to_string(),
            InstalledPluginRecord {
                package_name: "different-name".to_string(),
                spec: "github:acme/only".to_string(),
                version: "0.9.0".to_string(),
                ..InstalledPluginRecord::default()
            },
        );

        let merged = merge_market_listings(
            &[
                (BUILTIN_MARKET_ID.to_string(), official),
                (GITHUB_DISCOVER_MARKET_ID.to_string(), discover),
            ],
            &installed_map,
        );

        assert_eq!(merged.len(), 2);
        let shared = &merged[0];
        assert_eq!(shared.name, "Official Shared", "first sighting wins");
        assert!(shared.community);
        assert!(!shared.unverified, "official metadata wins on duplicates");
        assert_eq!(
            shared.market_ids,
            vec![BUILTIN_MARKET_ID, GITHUB_DISCOVER_MARKET_ID]
        );
        assert!(shared.installed);
        assert_eq!(shared.installed_version.as_deref(), Some("2.0.0"));

        let discovered = &merged[1];
        assert_eq!(discovered.package, "discover-only");
        assert!(discovered.unverified);
        assert_eq!(discovered.install_spec.as_deref(), Some("github:acme/only"));
        assert_eq!(discovered.owner.as_deref(), Some("acme"));
        assert_eq!(discovered.stars, Some(7));
        assert!(discovered.installed, "matched through install_spec");
        assert_eq!(discovered.installed_version.as_deref(), Some("0.9.0"));
    }

    #[test]
    fn filters_search_owner_install_spec_and_repository_and_hooks_as_middleware() {
        let listings = vec![
            MarketPluginListing {
                package: "alpha".to_string(),
                name: "Alpha".to_string(),
                kind: "provider".to_string(),
                owner: Some("owner-token".to_string()),
                install_spec: Some("github:spec-token/repo-name".to_string()),
                repository: Some("https://github.com/repo-org/alpha".to_string()),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "hook-plugin".to_string(),
                name: "Hook Plugin".to_string(),
                kind: "hooks".to_string(),
                owner: Some("hook-author".to_string()),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "middleware-plugin".to_string(),
                name: "Middleware Plugin".to_string(),
                kind: "middleware".to_string(),
                ..MarketPluginListing::default()
            },
        ];

        for needle in ["owner-token", "spec-token", "repo-org"] {
            let hits = filter_market_listings(listings.clone(), Some(needle), None);
            assert_eq!(hits.len(), 1, "search by {needle}");
            assert_eq!(hits[0].package, "alpha");
        }

        let middleware = filter_market_listings(listings.clone(), None, Some("middleware"));
        assert_eq!(
            middleware
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["hook-plugin", "middleware-plugin"],
            "hooks listings match the middleware filter"
        );

        let hooks_search = filter_market_listings(listings, Some("hook-author"), None);
        assert_eq!(hooks_search.len(), 1);
        assert_eq!(hooks_search[0].package, "hook-plugin");
    }
}
