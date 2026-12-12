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
//! `cache/magpie-dist-index.json` (wrapped with `fetched_at`, ten minute TTL,
//! matching Magpie) and `packages/.dist-tarballs/`. Neither URL is
//! configurable: a user-controlled source would turn this into
//! arbitrary-code installation.
//!
//! The workspace bookkeeping around a tarball install follows Magpie too: the
//! lock is read through [`lock_head`], tarballs neither `package.json` nor
//! `bun.lock` references are pruned, a lock that fell behind `package.json`
//! is reported for `bun update`, and Bun's copy in `node_modules` is checked
//! against the verified tarball rather than trusted from its exit status.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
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

/// How long a cached index stays usable without a network refresh. Ten
/// minutes, matching Magpie: a version packed since the last read should not
/// wait an hour to become visible.
pub const DIST_INDEX_TTL_SECS: i64 = 600;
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

/// The first complete JSON object/array of `bun.lock`, which is what Bun
/// actually reads.
///
/// Bun on Windows can overwrite a longer `bun.lock` with a shorter one without
/// truncating it, leaving old bytes after the closing brace; Bun goes on past
/// that tail (verified on 1.4.4), but reading it as lock entries would keep
/// stale tarballs alive and feed them to `bun update` at every command. A
/// buffer with no complete top-level object is returned unchanged.
pub fn lock_head(bytes: &[u8]) -> &[u8] {
    let mut depth: i64 = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().copied().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            match byte {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return &bytes[..index + 1];
                }
            }
            _ => {}
        }
    }
    bytes
}

/// One `"<name>": ["<name>@./.dist-tarballs/<file>", …]` entry of
/// `bun.lock`'s `packages`. Only the `["pkg@…` shape is matched, so the old
/// entries `[workspaces]` keeps are not mistaken for locked packages
/// (Magpie's `distLockedAt`).
fn dist_lock_entry_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(
            r#"\["((?:@[^"/@]+/)?[^"/@]+)@(?:file:)?(?:\./)?\.dist-tarballs/([A-Za-z0-9._-]+\.tgz)""#,
        )
        .expect("the dist lock pattern is valid")
    })
}

/// Whether `package.json` names the tarball anywhere, in the
/// `./.dist-tarballs/<file>` form this host writes or the `file:` form Bun may
/// rewrite it to. Searched as text because Bun 1.4.0 adds a tarball package
/// again instead of replacing it, and parsing would only see one key.
fn package_json_names_tarball(package_json: &[u8], file_name: &str) -> bool {
    let needle = format!(".dist-tarballs/{file_name}\"");
    package_json
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The tarball a `package.json` dependency spec points at, when it points
/// into the workspace's `.dist-tarballs`.
fn dist_tarball_file_from_spec(spec: &str) -> Option<String> {
    let mut normalized = spec.trim().replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("file:") {
        normalized = rest.to_string();
    }
    if let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    normalized
        .strip_prefix(".dist-tarballs/")
        .map(str::to_string)
}

/// Delete `.dist-tarballs/*.tgz` files that neither `package.json` nor
/// `bun.lock`'s `packages` references any more (entries only left in
/// `workspaces` do not keep an old tarball alive).
///
/// A tarball a previous version was installed from is dead weight once an
/// update moved the dependency elsewhere, and Magpie keeps the set bounded the
/// same way. A `bun.lock` that is present but unreadable leaves everything in
/// place: deleting a tarball still needed would break the next `bun install`.
pub fn prune_unused_tarballs(paths: &PluginPaths) {
    let packages_dir = paths.packages_dir();
    let package_json_path = packages_dir.join("package.json");
    let package_json = match fs::read(&package_json_path) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    let bun_lock_path = packages_dir.join("bun.lock");
    let bun_lock = match fs::read(&bun_lock_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            log::warn!("Failed to read '{}': {error}", bun_lock_path.display());
            return;
        }
    };

    let lock_text = String::from_utf8_lossy(lock_head(&bun_lock));
    let locked: HashSet<String> = dist_lock_entry_pattern()
        .captures_iter(&lock_text)
        .filter_map(|captures| {
            captures
                .get(2)
                .map(|file_name| file_name.as_str().to_string())
        })
        .collect();

    let tarball_dir = paths.dist_tarball_dir();
    let Ok(entries) = fs::read_dir(&tarball_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".tgz")
            || locked.contains(file_name)
            || package_json_names_tarball(&package_json, file_name)
        {
            continue;
        }
        if let Err(error) = fs::remove_file(&path) {
            log::warn!(
                "Failed to remove stale dist tarball '{}': {error}",
                path.display()
            );
        }
    }
}

/// Packages whose `bun.lock` entry still points at one `.dist-tarballs`
/// tarball while `package.json` already points at another one that exists.
///
/// Bun installs from the lock, so such a workspace silently keeps the old
/// version until the lock is sent back to `package.json`; `bun add` does not
/// do that on Bun 1.4.2 and 1.4.3. The caller runs `bun update` for the
/// returned names. Duplicates are dropped in first-seen order.
pub fn stale_locked_dist_packages(packages_dir: &Path) -> Vec<String> {
    let bun_lock = match fs::read(packages_dir.join("bun.lock")) {
        Ok(bytes) => bytes,
        Err(_) => return Vec::new(),
    };
    let package_json = match fs::read(packages_dir.join("package.json")) {
        Ok(bytes) => bytes,
        Err(_) => return Vec::new(),
    };
    let Ok(package) = serde_json::from_slice::<PackageJsonDependencies>(&package_json) else {
        return Vec::new();
    };

    let lock_text = String::from_utf8_lossy(lock_head(&bun_lock));
    let mut stale: Vec<String> = Vec::new();
    for captures in dist_lock_entry_pattern().captures_iter(&lock_text) {
        let Some(package_name) = captures.get(1) else {
            continue;
        };
        let Some(locked_file) = captures.get(2) else {
            continue;
        };
        let package_name = package_name.as_str();
        let locked_file = locked_file.as_str();
        let Some(current_spec) = package.dependencies.get(package_name) else {
            continue;
        };
        let Some(current_file) = dist_tarball_file_from_spec(current_spec) else {
            continue;
        };
        if current_file == locked_file {
            continue;
        }
        if !packages_dir
            .join(".dist-tarballs")
            .join(&current_file)
            .is_file()
        {
            continue;
        }
        // Bun 1.4.0 keeps both keys; the tarball it installs from is named
        // in the file, so package.json has not moved on from it.
        if package_json_names_tarball(&package_json, locked_file) {
            continue;
        }
        if !stale.iter().any(|entry| entry == package_name) {
            stale.push(package_name.to_string());
        }
    }
    stale
}

#[derive(Default, Deserialize)]
struct PackageJsonDependencies {
    #[serde(default)]
    dependencies: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
struct TarballManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    dependencies: HashMap<String, serde_json::Value>,
    #[serde(default, rename = "optionalDependencies")]
    optional_dependencies: HashMap<String, serde_json::Value>,
    #[serde(default, rename = "peerDependencies")]
    peer_dependencies: HashMap<String, serde_json::Value>,
    #[serde(default, rename = "bundleDependencies")]
    bundle_dependencies: Option<serde_json::Value>,
    #[serde(default, rename = "bundledDependencies")]
    bundled_dependencies: Option<serde_json::Value>,
}

/// One regular file of a tarball, by its path below the package folder.
struct TarballFile {
    bytes: Vec<u8>,
    /// Raw tar mode; only Unix reads it, to restore the executable bit.
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

/// Every regular file of an npm-pack tarball, by its path below the package
/// folder (the first component of each entry name, whatever it is called, as
/// Bun drops it).
///
/// A name that would leave the package (absolute path, drive/ADS colon, `..`,
/// backslash or NUL) is refused instead of skipped: a tarball that tries is
/// not one this host should install.
fn tarball_files(tarball_bytes: &[u8]) -> Result<HashMap<String, TarballFile>, String> {
    let decoder = flate2::read::GzDecoder::new(tarball_bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("the tarball can't be read: {error}"))?;
    let mut files = HashMap::new();
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("the tarball can't be read: {error}"))?;
        if entry.header().entry_type() != tar::EntryType::Regular {
            continue;
        }
        let Some(relative_path) = tarball_relative_path(&entry)? else {
            continue;
        };
        let mode = entry.header().mode().unwrap_or(0o644);
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|error| format!("the tarball can't be read: {error}"))?;
        files.insert(relative_path, TarballFile { bytes, mode });
    }
    if files.is_empty() {
        return Err("the tarball has no files".to_string());
    }
    Ok(files)
}

/// The path of a regular tar entry below its package folder, or `None` for an
/// entry naming the folder itself.
fn tarball_relative_path<R: Read>(entry: &tar::Entry<'_, R>) -> Result<Option<String>, String> {
    let raw = entry
        .path()
        .map_err(|error| format!("the tarball has an unreadable entry name: {error}"))?;
    let text = raw.to_string_lossy();
    if text.contains('\\') || text.contains('\0') || text.contains(':') {
        return Err(format!(
            "the tarball names '{text}', which escapes its package"
        ));
    }
    let mut trimmed = text.as_ref();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.starts_with('/') || trimmed.is_empty() {
        return Err(format!("the tarball names '{text}', outside its package"));
    }
    let mut segments = trimmed.split('/');
    let first = segments.next().unwrap_or_default();
    if first.is_empty() || first == "." || first == ".." {
        return Err(format!("the tarball names '{text}', outside its package"));
    }
    let relative: Vec<&str> = segments.collect();
    if relative.iter().all(|segment| segment.is_empty()) {
        return Ok(None);
    }
    if relative
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(format!("the tarball names '{text}', outside its package"));
    }
    Ok(Some(relative.join("/")))
}

/// Check that every file of `tarball_bytes` is present with identical bytes
/// under `node_modules/<package_name>`.
///
/// Bun can report "1 package installed" and exit 0 over a copy that is missing
/// a file (its install cache entry was cut short) and exit 1 over one it could
/// not copy at all, so the exit status alone proves nothing. Files the copy has
/// besides (Bun's `.bun-tag`) are ignored.
pub fn verify_installed_dist_copy(
    packages_dir: &Path,
    package_name: &str,
    tarball_bytes: &[u8],
) -> Result<(), String> {
    let files = tarball_files(tarball_bytes)?;
    let installed_root = packages_dir.join("node_modules").join(package_name);
    for (relative_path, file) in &files {
        let installed_path = installed_root.join(relative_path);
        let installed = match fs::read(&installed_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("{relative_path} is missing"))
            }
            Err(error) => return Err(format!("{relative_path} can't be read: {error}")),
        };
        if installed != file.bytes {
            return Err(format!("{relative_path} isn't the tarball's"));
        }
    }
    Ok(())
}

/// Write the package in `tarball_bytes` to `node_modules/<package_name>`
/// directly, for a Bun that cannot make the copy at all (a file of the old
/// copy held open on Windows).
///
/// Only a package without dependencies of its own is allowed: Bun would have
/// to install those. The `.bun-tag` written is the one Bun uses to accept an
/// installed tarball as up to date, so its later commands leave the copy
/// alone.
pub fn unpack_verified_dist_tarball(
    packages_dir: &Path,
    package_name: &str,
    tarball_bytes: &[u8],
) -> Result<(), String> {
    let files = tarball_files(tarball_bytes)?;
    let package_json = files
        .get("package.json")
        .ok_or_else(|| "the tarball has no package.json".to_string())?;
    let manifest: TarballManifest = serde_json::from_slice(&package_json.bytes)
        .map_err(|error| format!("the tarball's package.json is invalid: {error}"))?;
    if manifest.name.trim() != package_name {
        return Err(format!(
            "the tarball is '{}''s, not {package_name}'s",
            manifest.name
        ));
    }
    if !manifest.dependencies.is_empty()
        || !manifest.optional_dependencies.is_empty()
        || !manifest.peer_dependencies.is_empty()
        || !bundle_declaration_is_empty(manifest.bundle_dependencies.as_ref())
        || !bundle_declaration_is_empty(manifest.bundled_dependencies.as_ref())
    {
        return Err("the package has dependencies of its own, which only Bun installs".to_string());
    }

    let installed_root = packages_dir.join("node_modules").join(package_name);
    let parent = installed_root
        .parent()
        .ok_or_else(|| format!("'{}' has no parent directory", installed_root.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let temporary = parent.join(format!(
        ".{}-{}.tmp",
        sanitize_name_part(package_name),
        unique_token()
    ));
    fs::create_dir(&temporary)
        .map_err(|error| format!("Failed to create '{}': {error}", temporary.display()))?;

    let result = (|| -> Result<(), String> {
        for (relative_path, file) in &files {
            let destination = temporary.join(relative_path);
            if let Some(destination_parent) = destination.parent() {
                fs::create_dir_all(destination_parent).map_err(|error| {
                    format!(
                        "Failed to create '{}': {error}",
                        destination_parent.display()
                    )
                })?;
            }
            fs::write(&destination, &file.bytes)
                .map_err(|error| format!("Failed to write '{}': {error}", destination.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = if file.mode & 0o111 != 0 { 0o755 } else { 0o644 };
                fs::set_permissions(&destination, fs::Permissions::from_mode(mode)).map_err(
                    |error| {
                        format!(
                            "Failed to set permissions on '{}': {error}",
                            destination.display()
                        )
                    },
                )?;
            }
        }

        let digest = Sha512::digest(tarball_bytes);
        let bun_tag = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        );
        fs::write(temporary.join(".bun-tag"), bun_tag)
            .map_err(|error| format!("Failed to write the .bun-tag: {error}"))?;

        remove_tree_force(&installed_root);
        fs::rename(&temporary, &installed_root)
            .map_err(|error| format!("Failed to place '{}': {error}", installed_root.display()))
    })();
    if result.is_err() {
        remove_tree_force(&temporary);
    }
    result
}

/// `bundleDependencies` / `bundledDependencies` mean "no bundled dependency"
/// when absent, null, `false` or an empty array.
fn bundle_declaration_is_empty(value: Option<&serde_json::Value>) -> bool {
    match value {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(items)) => items.is_empty(),
        Some(serde_json::Value::Bool(bundled)) => !*bundled,
        _ => false,
    }
}

/// Remove a directory, clearing read-only attributes when a plain
/// `remove_dir_all` is refused. A read-only folder's files cannot be unlinked
/// on Unix, and Windows refuses to delete read-only files.
pub fn remove_tree_force(path: &Path) {
    if !path.exists() {
        return;
    }
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    make_tree_writable(path);
    let _ = fs::remove_dir_all(path);
}

fn make_tree_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_tree_writable(&entry.path());
            }
        }
    }
    let mut permissions = metadata.permissions();
    let mut changed = false;
    if permissions.readonly() {
        permissions.set_readonly(false);
        changed = true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = permissions.mode() | 0o700;
        if mode != permissions.mode() {
            permissions = fs::Permissions::from_mode(mode);
            changed = true;
        }
    }
    if changed {
        let _ = fs::set_permissions(path, permissions);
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

    fn build_tarball(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, body, executable) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(if *executable { 0o755 } else { 0o644 });
            header.set_entry_type(tar::EntryType::Regular);
            // Write the name bytes directly: `set_path` refuses `..`, and
            // one test needs a tarball that tries to escape its package.
            let name = path.as_bytes();
            header.as_gnu_mut().expect("GNU header").name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            builder.append(&header, *body).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn lock_head_stops_at_the_first_complete_object() {
        let lock = b"{\"packages\": {\"a\": [\"a@./.dist-tarballs/a.tgz\"]}}\nold-tail";
        assert_eq!(
            lock_head(lock),
            b"{\"packages\": {\"a\": [\"a@./.dist-tarballs/a.tgz\"]}}"
        );

        // Braces and escaped quotes inside strings do not count.
        let escaped = b"{\"key\": \"brace } and \\\" quote\", \"nested\": {\"b\": 1}}tail";
        assert_eq!(
            lock_head(escaped),
            b"{\"key\": \"brace } and \\\" quote\", \"nested\": {\"b\": 1}}"
        );

        // A buffer without a whole top-level object is returned as it is.
        let unterminated = b"{\"a\": 1";
        assert_eq!(lock_head(unterminated), unterminated.as_slice());
    }

    #[test]
    fn prune_unused_tarballs_keeps_every_referenced_tarball() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        let tarballs = paths.dist_tarball_dir();
        fs::create_dir_all(&tarballs).unwrap();
        for name in [
            "keep-package-json.tgz",
            "keep-dup-key.tgz",
            "keep-lock.tgz",
            "keep-both.tgz",
            "workspace-only.tgz",
            "orphan.tgz",
        ] {
            fs::write(tarballs.join(name), b"tarball").unwrap();
        }
        fs::create_dir_all(tarballs.join("nested")).unwrap();
        fs::write(tarballs.join("notes.txt"), b"not a tarball").unwrap();

        // Bun 1.4.0 can keep a package twice; both mentions count, and only
        // the text of package.json is trusted for them.
        fs::write(
            packages.join("package.json"),
            r#"{
                "dependencies": {
                    "keep-package-json": "./.dist-tarballs/keep-package-json.tgz",
                    "keep-dup-key": "file:.dist-tarballs/keep-dup-key.tgz",
                    "keep-dup-key": "./.dist-tarballs/keep-dup-key.tgz",
                    "semver": "^1.0.0"
                }
            }"#,
        )
        .unwrap();
        fs::write(
            packages.join("bun.lock"),
            r#"{
                "lockfileVersion": 1,
                "packages": {
                    "keep-lock": ["keep-lock@file:.dist-tarballs/keep-lock.tgz", "", {}, "sha512-x"],
                    "keep-both": ["keep-both@./.dist-tarballs/keep-both.tgz", "", {}, "sha512-x"]
                },
                "workspaces": {
                    "": {
                        "name": "ai-toolbox-plugins",
                        "dependencies": {
                            "workspace-only": "./.dist-tarballs/workspace-only.tgz"
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        prune_unused_tarballs(&paths);

        for name in [
            "keep-package-json.tgz",
            "keep-dup-key.tgz",
            "keep-lock.tgz",
            "keep-both.tgz",
        ] {
            assert!(tarballs.join(name).is_file(), "{name} must stay");
        }
        for name in ["workspace-only.tgz", "orphan.tgz"] {
            assert!(!tarballs.join(name).exists(), "{name} must be pruned");
        }
        assert!(
            tarballs.join("nested").is_dir(),
            "subdirectories are skipped"
        );
        assert!(
            tarballs.join("notes.txt").is_file(),
            "non-tarballs are skipped"
        );
    }

    #[test]
    fn prune_unused_tarballs_keeps_everything_when_the_lock_is_unreadable() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        let tarballs = paths.dist_tarball_dir();
        fs::create_dir_all(&tarballs).unwrap();
        fs::write(tarballs.join("orphan.tgz"), b"tarball").unwrap();
        fs::write(packages.join("package.json"), b"{\"dependencies\": {}}").unwrap();
        // A directory where the lock should be makes the read fail with an
        // error other than NotFound.
        fs::create_dir_all(packages.join("bun.lock")).unwrap();

        prune_unused_tarballs(&paths);

        assert!(tarballs.join("orphan.tgz").is_file());
    }

    fn write_workspace(packages: &Path, package_json: &str, bun_lock: &str) {
        fs::create_dir_all(packages).unwrap();
        fs::write(packages.join("package.json"), package_json).unwrap();
        fs::write(packages.join("bun.lock"), bun_lock).unwrap();
    }

    #[test]
    fn stale_locked_dist_packages_reports_a_lock_behind_package_json() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        fs::create_dir_all(packages.join(".dist-tarballs")).unwrap();
        fs::write(packages.join(".dist-tarballs/old.tgz"), b"old").unwrap();
        fs::write(packages.join(".dist-tarballs/new.tgz"), b"new").unwrap();

        let behind_lock = r#"{"lockfileVersion": 1, "packages": {
            "@magpie-community/demo": ["@magpie-community/demo@./.dist-tarballs/old.tgz", "", {}, "sha512-x"]
        }}"#;
        write_workspace(
            &packages,
            r#"{"dependencies": {"@magpie-community/demo": "./.dist-tarballs/new.tgz"}}"#,
            behind_lock,
        );
        assert_eq!(
            stale_locked_dist_packages(&packages),
            vec!["@magpie-community/demo"]
        );

        // A lock that already names package.json's tarball is consistent.
        write_workspace(
            &packages,
            r#"{"dependencies": {"@magpie-community/demo": "./.dist-tarballs/new.tgz"}}"#,
            r#"{"lockfileVersion": 1, "packages": {
                "@magpie-community/demo": ["@magpie-community/demo@./.dist-tarballs/new.tgz", "", {}, "sha512-x"]
            }}"#,
        );
        assert!(stale_locked_dist_packages(&packages).is_empty());

        // The tarball package.json moved on to must exist.
        fs::remove_file(packages.join(".dist-tarballs/new.tgz")).unwrap();
        write_workspace(
            &packages,
            r#"{"dependencies": {"@magpie-community/demo": "./.dist-tarballs/new.tgz"}}"#,
            behind_lock,
        );
        assert!(stale_locked_dist_packages(&packages).is_empty());

        // Bun 1.4.0 keeps both keys; package.json still names the locked
        // tarball somewhere, so the lock is not behind.
        fs::write(packages.join(".dist-tarballs/new.tgz"), b"new").unwrap();
        write_workspace(
            &packages,
            r#"{"dependencies": {
                "@magpie-community/demo": "./.dist-tarballs/old.tgz",
                "@magpie-community/demo": "./.dist-tarballs/new.tgz"
            }}"#,
            behind_lock,
        );
        assert!(stale_locked_dist_packages(&packages).is_empty());
    }

    #[test]
    fn verify_installed_dist_copy_checks_every_file_against_the_tarball() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        let tarball = build_tarball(&[
            ("package/index.js", b"export default 1;", false),
            ("package/lib/util.js", b"export const x = 1;", false),
        ]);
        let installed = packages.join("node_modules").join("@scope/demo");
        fs::create_dir_all(installed.join("lib")).unwrap();
        fs::write(installed.join("index.js"), b"export default 1;").unwrap();
        fs::write(installed.join("lib/util.js"), b"export const x = 1;").unwrap();
        // Bun's marker is an extra file and must not count.
        fs::write(installed.join(".bun-tag"), b"sha512-tag").unwrap();

        verify_installed_dist_copy(&packages, "@scope/demo", &tarball).unwrap();

        fs::remove_file(installed.join("lib/util.js")).unwrap();
        let error = verify_installed_dist_copy(&packages, "@scope/demo", &tarball).unwrap_err();
        assert!(error.contains("missing"), "{error}");

        fs::write(installed.join("lib/util.js"), b"export const x = 1;").unwrap();
        fs::write(installed.join("index.js"), b"tampered").unwrap();
        let error = verify_installed_dist_copy(&packages, "@scope/demo", &tarball).unwrap_err();
        assert!(error.contains("isn't the tarball's"), "{error}");

        let hostile = build_tarball(&[("package/../evil.js", b"x", false)]);
        let error = verify_installed_dist_copy(&packages, "@scope/demo", &hostile).unwrap_err();
        assert!(error.contains("outside its package"), "{error}");
    }

    #[test]
    fn unpack_verified_dist_tarball_writes_the_package_and_bun_tag() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        let tarball = build_tarball(&[
            (
                "package/package.json",
                br#"{"name":"@scope/demo","version":"1.0.0"}"#,
                false,
            ),
            ("package/index.js", b"export default 1;", false),
            ("package/bin/cli.js", b"#!/usr/bin/env node", true),
        ]);

        unpack_verified_dist_tarball(&packages, "@scope/demo", &tarball).unwrap();

        let installed = packages.join("node_modules").join("@scope/demo");
        assert_eq!(
            fs::read(installed.join("index.js")).unwrap(),
            b"export default 1;"
        );
        let digest = Sha512::digest(&tarball);
        let expected_tag = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        );
        assert_eq!(
            fs::read_to_string(installed.join(".bun-tag")).unwrap(),
            expected_tag
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(installed.join("bin/cli.js"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "the executable bit must survive");
        }

        // A package with its own dependencies cannot be unpacked directly.
        let with_dependencies = build_tarball(&[(
            "package/package.json",
            br#"{"name":"@scope/demo","dependencies":{"dep":"1.0.0"}}"#,
            false,
        )]);
        let error =
            unpack_verified_dist_tarball(&packages, "@scope/demo", &with_dependencies).unwrap_err();
        assert!(error.contains("dependencies of its own"), "{error}");

        // The tarball must belong to the package being installed.
        let other = build_tarball(&[(
            "package/package.json",
            br#"{"name":"@scope/other","version":"1.0.0"}"#,
            false,
        )]);
        let error = unpack_verified_dist_tarball(&packages, "@scope/demo", &other).unwrap_err();
        assert!(error.contains("not @scope/demo's"), "{error}");
    }

    #[test]
    fn remove_tree_force_clears_read_only_files() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("locked");
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join("file.txt");
        fs::write(&file, b"x").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();

        remove_tree_force(&directory);

        assert!(!directory.exists());
    }
}
