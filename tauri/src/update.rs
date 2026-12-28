use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::db::SqliteDbState;
use crate::http_client;

const GITHUB_REPO: &str = "coulsontl/ai-toolbox";
const STABLE_LATEST_JSON_URL: &str =
    "https://github.com/coulsontl/ai-toolbox/releases/latest/download/latest.json";
const BETA_LATEST_JSON_URL: &str =
    "https://github.com/coulsontl/ai-toolbox/releases/download/beta/latest.json";

/// Response from GitHub latest.json
#[derive(Debug, Serialize, Deserialize)]
struct LatestRelease {
    version: String,
    notes: Option<String>,
    pub_date: Option<String>,
    platforms: HashMap<String, PlatformInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PlatformInfo {
    signature: Option<String>,
    url: Option<String>,
}

/// Update check result
#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub has_update: bool,
    pub current_version: String,
    pub latest_version: String,
    pub release_url: String,
    pub release_notes: String,
    pub signature: Option<String>,
    pub url: Option<String>,
    /// Whether the offered build comes from the rolling prerelease on the
    /// fixed `beta` tag (only ever true with `receive_beta_updates` on).
    pub is_beta_channel: bool,
    /// Whether the running app is managed by Scoop. When true the in-app
    /// installer payload is dropped (see `check_for_updates`) and the user
    /// must upgrade via `scoop update ai-toolbox`.
    pub scoop_install: bool,
    /// Whether the running app was installed from the release `.deb`. When true
    /// the in-app installer payload is dropped (see `check_for_updates`) and the
    /// user must reinstall the package or switch to the AppImage build.
    pub deb_install: bool,
}

/// Check for updates from GitHub releases.
///
/// Uses the DB-backed proxy client when the database is available (normal
/// startup). When the database is not managed yet (recovery / "schema too
/// new" startup path), falls back to `create_client_with_env_proxy` which
/// honors `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` environment variables.
/// Whether update checks also consider the rolling prerelease published on
/// the fixed `beta` tag (AppSettings `receive_beta_updates`). Unknown or
/// missing settings read as off.
fn beta_channel_enabled(app: &tauri::AppHandle) -> bool {
    app.try_state::<SqliteDbState>()
        .and_then(|state| {
            crate::settings::store::load_settings_from_sqlite_state(&state)
                .map(|settings| settings.receive_beta_updates)
                .ok()
        })
        .unwrap_or(false)
}

fn configured_update_github_mirror(app: &tauri::AppHandle) -> String {
    app.try_state::<SqliteDbState>()
        .and_then(|state| {
            crate::settings::store::load_settings_from_sqlite_state(&state)
                .map(|settings| settings.update_github_mirror)
                .ok()
        })
        .unwrap_or_default()
}

pub(crate) use crate::update_mirror::{
    apply_update_github_mirror, normalize_update_github_mirror,
};

fn resolve_update_github_mirror(
    app: &tauri::AppHandle,
    mirror_override: Option<&str>,
) -> Result<String, String> {
    match mirror_override {
        Some(raw) => normalize_update_github_mirror(raw),
        None => normalize_update_github_mirror(&configured_update_github_mirror(app)),
    }
}

fn format_mirror_suffix(mirror: &str) -> String {
    if mirror.is_empty() {
        String::new()
    } else {
        format!(" (mirror: {mirror})")
    }
}

async fn fetch_latest_release(
    app: &tauri::AppHandle,
    url: &str,
    mirror: &str,
) -> Result<LatestRelease, String> {
    let effective_url = apply_update_github_mirror(url, mirror);
    let mirror_suffix = format_mirror_suffix(mirror);

    // Prefer DB-backed proxy client; in recovery mode (DB not managed) use
    // an env-proxy client.
    let response = match app.try_state::<SqliteDbState>() {
        Some(state) => {
            let client = http_client::client(&state).await?;
            client.get(&effective_url).send().await
        }
        None => {
            let client = http_client::create_client_with_env_proxy(30)?;
            client.get(&effective_url).send().await
        }
    }
    .map_err(|e| format!("Failed to fetch latest.json{mirror_suffix}: {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Failed to fetch latest.json{mirror_suffix}: HTTP {}",
            response.status()
        ));
    }

    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse latest.json{mirror_suffix}: {e}"))
}

/// One channel's latest.json plus which channel it came from.
struct UpdateCandidate {
    release: LatestRelease,
    beta_channel: bool,
}

/// Picks the update candidate for this installation.
///
/// With the beta channel off this is simply the stable release. With it on,
/// the candidate is the semver-newer of the stable release and the rolling
/// prerelease on the fixed `beta` tag, so a shipped stable supersedes an
/// older beta and a fresh beta supersedes the stable again. A missing or
/// unreachable beta release degrades to the stable candidate: the beta
/// channel simply has nothing newer to offer yet.
///
/// `force_beta` is the database-free escape hatch used by the startup
/// recovery screen. The `receive_beta_updates` preference lives in the SQLite
/// database, which is exactly what is unreadable there (a `user_version`
/// newer than this build supports), so a recovery user would otherwise never
/// be offered the one build that can open their data. The user opts in
/// explicitly by pressing "Try beta", and that check must not be silent: a
/// failed beta fetch returns an error instead of degrading to the stable
/// candidate, because "already up to date" would be a lie with no in-app
/// alternative left to try.
async fn select_update_candidate(
    app: &tauri::AppHandle,
    force_beta: bool,
    mirror: &str,
) -> Result<UpdateCandidate, String> {
    let stable = fetch_latest_release(app, STABLE_LATEST_JSON_URL, mirror).await?;
    if !force_beta && !beta_channel_enabled(app) {
        return Ok(UpdateCandidate {
            release: stable,
            beta_channel: false,
        });
    }

    match fetch_latest_release(app, BETA_LATEST_JSON_URL, mirror).await {
        Ok(beta) => {
            let beta_version = beta.version.trim_start_matches('v');
            let stable_version = stable.version.trim_start_matches('v');
            if compare_versions(beta_version, stable_version) > 0 {
                Ok(UpdateCandidate {
                    release: beta,
                    beta_channel: true,
                })
            } else {
                Ok(UpdateCandidate {
                    release: stable,
                    beta_channel: false,
                })
            }
        }
        Err(error) if force_beta => Err(error),
        Err(_) => Ok(UpdateCandidate {
            release: stable,
            beta_channel: false,
        }),
    }
}

/// Stable releases are tagged `v<version>`; the beta channel is the rolling
/// `beta` tag.
fn github_release_tag(latest_version: &str, is_beta_channel: bool) -> String {
    if is_beta_channel {
        "beta".to_string()
    } else {
        format!("v{}", latest_version)
    }
}

fn release_body_from_payload(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("body")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|body| !body.is_empty())
        .map(str::to_string)
}

/// The GitHub release body is what the maintainer writes on the release page;
/// `latest.json` only carries a placeholder generated by the release workflow,
/// so it is used only when the API body is unavailable (offline, rate limited,
/// or a not-yet-published draft).
fn resolve_release_notes(release_body: Option<String>, manifest_notes: Option<String>) -> String {
    release_body
        .or_else(|| {
            manifest_notes
                .map(|notes| notes.trim().to_string())
                .filter(|notes| !notes.is_empty())
        })
        .unwrap_or_default()
}

async fn fetch_release_body_from_url(client: &reqwest::Client, url: &str) -> Option<String> {
    let response = client
        .get(url)
        // GitHub rejects requests without a User-Agent header.
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "ai-toolbox-updater")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }

    let payload: serde_json::Value = response.json().await.ok()?;
    release_body_from_payload(&payload)
}

async fn fetch_release_body(
    app: &tauri::AppHandle,
    release_tag: &str,
    mirror: &str,
) -> Option<String> {
    let direct_url = format!(
        "https://api.github.com/repos/{}/releases/tags/{}",
        GITHUB_REPO, release_tag
    );

    // Prefer the DB-backed proxy client; in recovery mode (DB not managed) use
    // an env-proxy client, mirroring `fetch_latest_release`.
    let client = match app.try_state::<SqliteDbState>() {
        Some(state) => http_client::client(&state).await.ok()?,
        None => http_client::create_client_with_env_proxy(30).ok()?,
    };

    // Some download-only mirrors (e.g. ghfast.top / ghproxy.net) return 403 for
    // `api.github.com`; fall back to direct API once so release notes stay
    // best-effort without blocking update checks.
    if !mirror.is_empty() {
        let mirrored_url = apply_update_github_mirror(&direct_url, mirror);
        if let Some(body) = fetch_release_body_from_url(&client, &mirrored_url).await {
            return Some(body);
        }
    }

    fetch_release_body_from_url(&client, &direct_url).await
}

#[tauri::command]
pub async fn check_for_updates(
    app: tauri::AppHandle,
    force_beta: Option<bool>,
    mirror_override: Option<String>,
) -> Result<UpdateCheckResult, String> {
    // Get current version from package info
    let current_version = app.package_info().version.to_string();

    // Detect current platform
    let current_platform = detect_current_platform();

    let mirror = resolve_update_github_mirror(&app, mirror_override.as_deref())?;
    let candidate = select_update_candidate(&app, force_beta.unwrap_or(false), &mirror).await?;
    let release = candidate.release;
    let is_beta_channel = candidate.beta_channel;

    let latest_version = release.version.trim_start_matches('v').to_string();

    // The release page body is the real changelog; the manifest notes are a
    // workflow placeholder, so they only serve as the offline fallback.
    let release_body = fetch_release_body(
        &app,
        &github_release_tag(&latest_version, is_beta_channel),
        &mirror,
    )
    .await;

    // Defense against a partial manifest (a build round still uploading, or
    // any channel publishing for other platforms only): a version whose
    // platforms map has no entry for this machine is not an update for it,
    // whatever the version number says.
    let platform_ready = release
        .platforms
        .get(&current_platform)
        .is_some_and(|info| info.url.as_deref().is_some_and(|url| !url.is_empty()));

    let has_update = platform_ready && compare_versions(&latest_version, &current_version) > 0;

    // Get signature and url for current platform
    let platform_info = release.platforms.get(&current_platform);
    let mut signature = platform_info
        .and_then(|p| p.signature.clone())
        .filter(|s| !s.is_empty());
    let mut url = platform_info
        .and_then(|p| p.url.clone())
        .filter(|s| !s.is_empty());

    let scoop_install = is_scoop_install();
    let deb_install = is_deb_install_async().await;

    // Package-managed installs cannot be replaced by the in-app updater:
    // - Scoop lives under `<scoop>\apps\...`; running the in-app NSIS updater
    //   would create a second copy outside Scoop's control while the
    //   Scoop-managed copy stays stale.
    // - A dpkg install lives at `/usr/bin/...`, which makes
    //   `tauri-plugin-updater` take its deb branch and reject the AppImage
    //   bytes that `latest.json` publishes under `linux-x86_64`.
    // Drop the installer payload so every frontend path degrades to opening
    // the release page instead.
    if scoop_install || deb_install {
        signature = None;
        url = None;
    }

    Ok(UpdateCheckResult {
        has_update,
        current_version,
        latest_version: latest_version.clone(),
        release_url: if is_beta_channel {
            format!("https://github.com/{}/releases/tag/beta", GITHUB_REPO)
        } else {
            format!(
                "https://github.com/{}/releases/tag/v{}",
                GITHUB_REPO, latest_version
            )
        },
        release_notes: resolve_release_notes(release_body, release.notes),
        signature,
        url,
        is_beta_channel,
        scoop_install,
        deb_install,
    })
}

/// Whether the running executable is managed by Scoop (Windows package manager).
#[allow(unreachable_code)]
pub fn is_scoop_install() -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe_path) = std::env::current_exe() {
            let roots: Vec<String> = ["SCOOP", "SCOOP_GLOBAL"]
                .into_iter()
                .filter_map(|name| std::env::var_os(name))
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            return is_scoop_install_path(&exe_path.to_string_lossy(), &roots);
        }
        return false;
    }

    false
}

/// Pure path check for Scoop-managed executables (case-insensitive).
#[cfg(any(target_os = "windows", test))]
fn is_scoop_install_path(exe_path: &str, roots: &[String]) -> bool {
    let normalize = |path: &str| {
        let normalized = path.replace('/', "\\").to_lowercase();
        let normalized = if let Some(suffix) = normalized.strip_prefix(r"\\?\unc\") {
            format!(r"\\{suffix}")
        } else {
            normalized
                .strip_prefix(r"\\?\")
                .unwrap_or(&normalized)
                .to_string()
        };
        normalized.trim_end_matches('\\').to_string()
    };
    let normalized_exe = normalize(exe_path);
    normalized_exe.contains("\\scoop\\apps\\")
        || roots
            .iter()
            .filter(|root| !root.trim().is_empty())
            .any(|root| normalized_exe.starts_with(&format!("{}\\apps\\", normalize(root))))
}

/// Whether the running executable is managed by the system package manager
/// (`dpkg`), i.e. the app was installed from the release `.deb`.
///
/// `tauri-plugin-updater` picks the install strategy from the *running binary*,
/// not from the payload: an executable under `/usr/...` that `dpkg -S` claims
/// selects its `install_deb` branch, and that branch rejects the AppImage bytes
/// published under `linux-x86_64` with `InvalidUpdaterFormat`. Publishing a deb
/// payload instead would not fix it either — `install_deb` needs `pkexec`,
/// `zenity` / `kdialog`, or an interactive terminal `sudo` for elevation, none
/// of which exist in a plain GUI session (and none at all inside WSL). So a deb
/// install can never self-update; report it and let the user reinstall the
/// package or switch to the AppImage build.
#[allow(unreachable_code)]
pub fn is_deb_install() -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(exe_path) = std::env::current_exe() else {
            return false;
        };
        let exe_path = exe_path.to_string_lossy().into_owned();
        if !is_deb_install_path(&exe_path) {
            return false;
        }
        // Only trust `/usr/...` when the package database actually claims the
        // file, so an AppImage dropped into `/usr/local` by hand still keeps the
        // in-app updater.
        return std::process::Command::new("dpkg")
            .args(["-S", exe_path.as_str()])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
    }

    false
}

/// Pure path check for dpkg-managed executables: the deb bundle always installs
/// the binary to `/usr/bin/<name>`.
#[cfg(any(target_os = "linux", test))]
fn is_deb_install_path(exe_path: &str) -> bool {
    exe_path.starts_with("/usr/")
}

/// `is_deb_install` shells out to `dpkg`, which can block for a long time behind
/// a package-manager lock; keep it off the async runtime (see "Async Runtime
/// Safety" in `AGENTS.md`).
async fn is_deb_install_async() -> bool {
    tauri::async_runtime::spawn_blocking(is_deb_install)
        .await
        .unwrap_or(false)
}

/// Detect current platform string for matching latest.json
#[allow(unreachable_code)]
fn detect_current_platform() -> String {
    #[cfg(target_os = "windows")]
    {
        return "windows-x86_64".to_string();
    }

    #[cfg(target_os = "linux")]
    {
        return "linux-x86_64".to_string();
    }

    #[cfg(target_os = "macos")]
    {
        #[cfg(target_arch = "aarch64")]
        {
            return "darwin-aarch64".to_string();
        }
        #[cfg(target_arch = "x86_64")]
        {
            return "darwin-x86_64".to_string();
        }
    }

    "unknown".to_string()
}

/// The downloaded installer is verified with minisign, so the updater's HTTP
/// client must return the original bytes instead of auto-decoding them.
fn disable_updater_content_decoding(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    builder.no_gzip().no_brotli().no_zstd().no_deflate()
}

/// Run the updater plugin: check for an available update and, if present,
/// download + install it while emitting `update-download-progress` events.
///
/// This is DB-free; proxy handling is the caller's responsibility (the
/// `tauri-plugin-updater` reads `HTTP_PROXY` / `HTTPS_PROXY` env vars).
async fn run_updater_download(
    app: &tauri::AppHandle,
    force_beta: bool,
    mirror: &str,
) -> Result<bool, String> {
    let mirror_suffix = format_mirror_suffix(mirror);
    // Re-run the channel selection instead of caching the check result:
    // another channel may have published between check and install. The
    // plugin's own endpoint list is failover, not newest-wins, so exactly one
    // endpoint — the winning channel's — is configured here.
    let candidate = select_update_candidate(app, force_beta, mirror).await?;
    let updater = if candidate.beta_channel || !mirror.is_empty() {
        let base_manifest_url = if candidate.beta_channel {
            BETA_LATEST_JSON_URL
        } else {
            STABLE_LATEST_JSON_URL
        };
        let endpoint = apply_update_github_mirror(base_manifest_url, mirror)
            .parse()
            .map_err(|e| format!("Invalid update endpoint{mirror_suffix}: {e}"))?;
        app.updater_builder()
            .configure_client(disable_updater_content_decoding)
            .endpoints(vec![endpoint])
            .map_err(|e| format!("Failed to configure the update endpoint{mirror_suffix}: {e}"))?
            .build()
            .map_err(|e| format!("Failed to build the updater: {e}"))?
    } else {
        app.updater_builder()
            .configure_client(disable_updater_content_decoding)
            .build()
            .map_err(|e| e.to_string())?
    };
    let update = updater
        .check()
        .await
        .map_err(|e| format!("Failed to check for updates{mirror_suffix}: {e}"))?;

    match update {
        Some(mut update) => {
            // `latest.json` always publishes direct github.com asset URLs.
            // Rewrite `download_url` to go through the chosen mirror while
            // keeping `tauri-plugin-updater`'s built-in minisign signature check.
            if !mirror.is_empty() {
                let mirrored_download =
                    apply_update_github_mirror(update.download_url.as_str(), mirror);
                update.download_url = mirrored_download
                    .parse()
                    .map_err(|e| format!("Invalid mirrored download URL{mirror_suffix}: {e}"))?;
            }

            // Emit download started event
            let _ = app.emit(
                "update-download-progress",
                serde_json::json!({
                    "status": "started",
                    "progress": 0,
                    "downloaded": 0,
                    "total": 0,
                    "speed": 0
                }),
            );

            // Download and install with speed calculation
            let downloaded = AtomicU64::new(0);
            let mut last_downloaded = 0u64;
            let mut last_time = Instant::now();
            let mut speed: f64 = 0.0;

            let install_result = update
                .download_and_install(
                    |chunk_length, content_length| {
                        downloaded.fetch_add(chunk_length as u64, Ordering::SeqCst);
                        let current_downloaded = downloaded.load(Ordering::SeqCst);

                        // Calculate download speed
                        let now = Instant::now();
                        let elapsed = now.duration_since(last_time);

                        if elapsed >= Duration::from_millis(200) {
                            let bytes_since_last =
                                current_downloaded.saturating_sub(last_downloaded);
                            if bytes_since_last > 0 {
                                // Speed in bytes per second
                                let speed_calc = bytes_since_last as f64 / elapsed.as_secs_f64();
                                // Use exponential moving average for smoother display
                                if speed == 0.0 {
                                    speed = speed_calc;
                                } else {
                                    speed = speed * 0.7 + speed_calc * 0.3;
                                }
                            }
                            last_downloaded = current_downloaded;
                            last_time = now;
                        }

                        if let Some(total) = content_length {
                            let percentage =
                                (current_downloaded as f64 / total as f64 * 100.0) as u32;
                            // Emit progress event with speed
                            let _ = app.emit(
                                "update-download-progress",
                                serde_json::json!({
                                    "status": "downloading",
                                    "progress": percentage,
                                    "downloaded": current_downloaded,
                                    "total": total,
                                    "speed": speed as u64
                                }),
                            );
                        }
                    },
                    || {
                        let current_downloaded = downloaded.load(Ordering::SeqCst);
                        // Emit installing event
                        let _ = app.emit(
                            "update-download-progress",
                            serde_json::json!({
                                "status": "installing",
                                "progress": 100,
                                "downloaded": current_downloaded,
                                "total": current_downloaded,
                                "speed": 0
                            }),
                        );
                    },
                )
                .await;

            match install_result {
                Ok(_) => {
                    println!("Update installed successfully");
                    Ok(true)
                }
                Err(e) => {
                    let error_msg = format!("Failed to install update{mirror_suffix}: {e}");
                    // `tauri-plugin-updater`'s own records are filtered out of the
                    // app log file (see `setup_logging`), so keep the reason on a
                    // target the file accepts. Without this a failed auto-update
                    // leaves no trace anywhere the user can retrieve.
                    log::warn!("{}", error_msg);
                    eprintln!("{}", error_msg);
                    Err(error_msg)
                }
            }
        }
        None => Err("No update available".to_string()),
    }
}

/// Install the update.
///
/// When the database is available (normal startup), the in-app proxy config is
/// read from the DB and applied to `HTTP_PROXY` / `HTTPS_PROXY` env vars so
/// the updater plugin picks it up. In recovery mode (DB not managed), env
/// vars are left untouched and the updater inherits system / environment
/// proxy settings.
#[tauri::command]
pub async fn install_update(
    app: tauri::AppHandle,
    force_beta: Option<bool>,
    mirror_override: Option<String>,
) -> Result<bool, String> {
    if is_scoop_install() {
        return Err(
            "Scoop-managed installations must be updated with scoop update ai-toolbox".to_string(),
        );
    }
    if is_deb_install_async().await {
        return Err(
            "deb-managed installations must be updated by reinstalling the .deb package or by switching to the AppImage build".to_string(),
        );
    }

    let mirror = resolve_update_github_mirror(&app, mirror_override.as_deref())?;
    // Snapshot proxy-related env vars so we can always restore them, regardless
    // of whether we touched them (no-op restore in recovery mode).
    let old_http_proxy = std::env::var("HTTP_PROXY").ok();
    let old_https_proxy = std::env::var("HTTPS_PROXY").ok();
    let old_http_proxy_lower = std::env::var("http_proxy").ok();
    let old_https_proxy_lower = std::env::var("https_proxy").ok();

    // Only apply DB-backed proxy when the database is actually available.
    if let Some(state) = app.try_state::<SqliteDbState>() {
        let (proxy_mode, proxy_url) = http_client::get_proxy_from_settings(&state).await?;

        // Set proxy environment variables for the updater plugin
        // (tauri-plugin-updater reads these env vars for proxy configuration)
        match proxy_mode {
            http_client::ProxyMode::Direct => {
                std::env::remove_var("HTTP_PROXY");
                std::env::remove_var("HTTPS_PROXY");
                std::env::remove_var("http_proxy");
                std::env::remove_var("https_proxy");
            }
            http_client::ProxyMode::Custom => {
                if !proxy_url.is_empty() {
                    std::env::set_var("HTTP_PROXY", &proxy_url);
                    std::env::set_var("HTTPS_PROXY", &proxy_url);
                    std::env::set_var("http_proxy", &proxy_url);
                    std::env::set_var("https_proxy", &proxy_url);
                }
            }
            http_client::ProxyMode::System => {}
        }
    }
    // else: recovery mode — leave env vars as-is (system / env proxy).

    // The flag has to survive the install path too: `run_updater_download`
    // re-selects the channel, and without it a forced beta check would be
    // followed by a stable-only install that fails with "No update available".
    let result = run_updater_download(&app, force_beta.unwrap_or(false), &mirror).await;

    // Restore original environment variables
    if let old @ Some(_) = old_http_proxy {
        std::env::set_var("HTTP_PROXY", old.unwrap());
    } else {
        std::env::remove_var("HTTP_PROXY");
    }
    if let old @ Some(_) = old_https_proxy {
        std::env::set_var("HTTPS_PROXY", old.unwrap());
    } else {
        std::env::remove_var("HTTPS_PROXY");
    }
    if let old @ Some(_) = old_http_proxy_lower {
        std::env::set_var("http_proxy", old.unwrap());
    } else {
        std::env::remove_var("http_proxy");
    }
    if let old @ Some(_) = old_https_proxy_lower {
        std::env::set_var("https_proxy", old.unwrap());
    } else {
        std::env::remove_var("https_proxy");
    }

    result
}

/// Directory name pattern the updater leaves in the temp folder on Windows:
/// `{app_name}-{version}-updater-{6 random alphanumeric chars}`.
#[cfg(any(target_os = "windows", test))]
fn leftover_installer_version<'a>(dir_name: &'a str, app_name: &str) -> Option<&'a str> {
    let (version, random) = dir_name
        .strip_prefix(app_name)?
        .strip_prefix('-')?
        .rsplit_once("-updater-")?;
    (random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then_some(version)
}

/// Whether `version` is a semver release/prerelease with a three-part numeric
/// core (e.g. `1.2.8` or `1.2.9-beta.261228a`).
#[cfg(any(target_os = "windows", test))]
fn is_installer_version(version: &str) -> bool {
    let (core, prerelease) = match version.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (version, None),
    };
    let core_parts: Vec<&str> = core.split('.').collect();
    if core_parts.len() != 3
        || core_parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    match prerelease {
        None => true,
        Some(prerelease) => {
            !prerelease.is_empty()
                && prerelease.split('.').all(|identifier| {
                    !identifier.is_empty()
                        && identifier
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        }
    }
}

/// Installer file names `tauri-plugin-updater` writes inside its temp
/// directory for the raw MSI and NSIS payloads.
#[cfg(any(target_os = "windows", test))]
fn expected_installer_file_names(app_name: &str, version: &str) -> [String; 2] {
    [
        format!("{app_name}-{version}-installer.msi"),
        format!("{app_name}-{version}-installer.exe"),
    ]
}

/// Remove update installer directories the updater left in the temp folder,
/// returning how many directories were removed.
///
/// On Windows `tauri-plugin-updater` writes the installer into a temp
/// directory it deliberately keeps, launches msiexec / the NSIS installer and
/// exits the process immediately, leaving one directory behind per in-app
/// update. Only directories whose name matches the updater's own pattern are
/// touched, only the expected MSI/NSIS installer file is deleted, and the
/// directory is removed only once it is empty. Directories for versions newer
/// than the running build are kept because they may be about to be installed;
/// a file the installer still holds is skipped and retried on the next start.
#[cfg(any(target_os = "windows", test))]
fn remove_leftover_installers(
    temp_dir: &std::path::Path,
    app_name: &str,
    current_version: &str,
) -> usize {
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(version) = name
            .to_str()
            .and_then(|name| leftover_installer_version(name, app_name))
            .filter(|version| is_installer_version(version))
        else {
            continue;
        };
        if compare_versions(version, current_version) > 0
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }

        let dir = entry.path();
        let mut failed = false;
        for file_name in expected_installer_file_names(app_name, version) {
            let installer = dir.join(&file_name);
            match std::fs::remove_file(&installer) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    log::warn!("清理旧安装包失败 ({}): {error}", installer.display());
                    failed = true;
                }
            }
        }
        if failed {
            continue;
        }
        match std::fs::remove_dir(&dir) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("清理旧安装包目录失败 ({}): {error}", dir.display()),
        }
    }
    removed
}

/// Clean up leftover Windows update installer directories one minute after
/// startup. Called on a blocking worker because it touches the filesystem.
#[cfg(target_os = "windows")]
pub fn clean_up_leftover_installers(app: &tauri::AppHandle) {
    let package = app.package_info();
    let version = package.version.to_string();
    let removed = remove_leftover_installers(&std::env::temp_dir(), &package.name, &version);
    if removed > 0 {
        log::info!("已清理 {removed} 个旧的更新安装包目录");
    }
}

/// Compare two version strings (e.g., "1.2.3" vs "1.2.4")
/// Returns: 1 if v1 > v2, -1 if v1 < v2, 0 if equal
/// One dot- or hyphen-separated semver identifier. Numeric identifiers
/// compare numerically and rank below alphanumeric ones (semver §11).
enum VersionIdentifier {
    Numeric(u64),
    Alphanumeric(String),
}

fn parse_identifiers(text: &str) -> Vec<VersionIdentifier> {
    text.split('.')
        .map(|part| match part.parse::<u64>() {
            Ok(number) if !part.starts_with('0') || part == "0" => {
                VersionIdentifier::Numeric(number)
            }
            _ => VersionIdentifier::Alphanumeric(part.to_string()),
        })
        .collect()
}

fn compare_identifiers(left: &[VersionIdentifier], right: &[VersionIdentifier]) -> i32 {
    for index in 0..left.len().max(right.len()) {
        let ordering = match (left.get(index), right.get(index)) {
            (Some(VersionIdentifier::Numeric(a)), Some(VersionIdentifier::Numeric(b))) => a.cmp(b),
            (Some(VersionIdentifier::Numeric(_)), Some(VersionIdentifier::Alphanumeric(_))) => {
                std::cmp::Ordering::Less
            }
            (Some(VersionIdentifier::Alphanumeric(_)), Some(VersionIdentifier::Numeric(_))) => {
                std::cmp::Ordering::Greater
            }
            (
                Some(VersionIdentifier::Alphanumeric(a)),
                Some(VersionIdentifier::Alphanumeric(b)),
            ) => a.cmp(b),
            (Some(_), None) => std::cmp::Ordering::Greater,
            (None, Some(_)) => std::cmp::Ordering::Less,
            (None, None) => std::cmp::Ordering::Equal,
        };
        match ordering {
            std::cmp::Ordering::Less => return -1,
            std::cmp::Ordering::Greater => return 1,
            std::cmp::Ordering::Equal => continue,
        }
    }
    0
}

/// Full semver comparison, prerelease identifiers included.
///
/// Beyond the plain numeric core this encodes the two rules the rolling beta
/// channel relies on: `1.2.1 > 1.2.1-beta.<stamp>` (a shipped stable
/// supersedes its betas) and `beta.261024b > beta.261024a` (alphanumeric
/// identifiers compare per ASCII, which keeps dictionary order equal to
/// chronological order for the `YYMMDD<letter>` stamp). Build metadata after
/// `+` is ignored, as semver prescribes.
fn split_version(value: &str) -> (&str, Option<&str>) {
    match value.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (value, None),
    }
}

fn strip_version(value: &str) -> &str {
    value.trim().trim_start_matches('v')
}

fn compare_versions(v1: &str, v2: &str) -> i32 {
    let core_numbers = |core: &str| -> Vec<u64> {
        core.split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };

    let (core1, prerelease1) = split_version(strip_version(v1));
    let (core2, prerelease2) = split_version(strip_version(v2));
    let numbers1 = core_numbers(core1);
    let numbers2 = core_numbers(core2);

    for index in 0..numbers1.len().max(numbers2.len()) {
        let a = numbers1.get(index).copied().unwrap_or(0);
        let b = numbers2.get(index).copied().unwrap_or(0);
        if a != b {
            return if a > b { 1 } else { -1 };
        }
    }

    match (prerelease1, prerelease2) {
        (None, None) => 0,
        // A version without a prerelease outranks the same version with one.
        (None, Some(_)) => 1,
        (Some(_), None) => -1,
        (Some(left), Some(right)) => {
            compare_identifiers(&parse_identifiers(left), &parse_identifiers(right))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        github_release_tag, is_deb_install_path, is_scoop_install_path,
        leftover_installer_version, release_body_from_payload, remove_leftover_installers,
        resolve_release_notes,
    };

    #[test]
    fn builds_release_tags_for_both_channels() {
        assert_eq!(github_release_tag("1.2.4", false), "v1.2.4");
        assert_eq!(github_release_tag("1.2.4", true), "beta");
    }

    #[test]
    fn extracts_trimmed_release_body() {
        let payload = serde_json::json!({
            "body": "  ## What's Changed\n\n- item  \n",
        });
        assert_eq!(
            release_body_from_payload(&payload).as_deref(),
            Some("## What's Changed\n\n- item"),
        );
    }

    #[test]
    fn ignores_empty_or_missing_release_body() {
        assert!(release_body_from_payload(&serde_json::json!({ "body": "  " })).is_none());
        assert!(release_body_from_payload(&serde_json::json!({ "body": null })).is_none());
        assert!(release_body_from_payload(&serde_json::json!({})).is_none());
    }

    #[test]
    fn release_body_wins_and_manifest_notes_are_the_fallback() {
        assert_eq!(
            resolve_release_notes(Some("real notes".to_string()), Some("Release v1.2.4".to_string())),
            "real notes",
        );
        assert_eq!(
            resolve_release_notes(None, Some("Release v1.2.4".to_string())),
            "Release v1.2.4",
        );
        assert_eq!(resolve_release_notes(None, Some("   ".to_string())), "");
        assert_eq!(resolve_release_notes(None, None), "");
    }

    #[test]
    fn detects_per_user_scoop_install() {
        assert!(is_scoop_install_path(
            "C:\\Users\\foo\\scoop\\apps\\ai-toolbox\\1.1.4\\ai-toolbox.exe",
            &[],
        ));
    }

    #[test]
    fn detects_global_and_verbatim_paths_case_insensitively() {
        assert!(is_scoop_install_path(
            "C:\\Program Files\\Scoop\\apps\\ai-toolbox\\1.1.4\\ai-toolbox.exe",
            &[],
        ));
        assert!(is_scoop_install_path(
            "\\\\?\\D:\\Scoop\\Apps\\ai-toolbox\\1.1.4\\ai-toolbox.exe",
            &[],
        ));
    }

    #[test]
    fn rejects_non_scoop_paths() {
        assert!(!is_scoop_install_path(
            "C:\\Program Files\\AI Toolbox\\ai-toolbox.exe",
            &[],
        ));
        assert!(!is_scoop_install_path(
            "C:\\Users\\foo\\AppData\\Local\\AI Toolbox\\ai-toolbox.exe",
            &[],
        ));
        // "scoopless\apps" must not match "\scoop\apps\"
        assert!(!is_scoop_install_path(
            "C:\\Users\\foo\\scoopless\\apps\\ai-toolbox\\ai-toolbox.exe",
            &[],
        ));
    }

    #[test]
    fn detects_deb_install_paths() {
        // The deb bundle installs the binary to `/usr/bin/<name>`.
        assert!(is_deb_install_path("/usr/bin/ai-toolbox"));
        assert!(is_deb_install_path("/usr/lib/AI Toolbox/ai-toolbox"));
    }

    #[test]
    fn rejects_non_deb_install_paths() {
        // An AppImage anywhere outside `/usr` keeps the in-app updater.
        assert!(!is_deb_install_path(
            "/home/foo/Downloads/AI.Toolbox_1.1.7_amd64.AppImage"
        ));
        assert!(!is_deb_install_path(
            "/mnt/c/Users/foo/Downloads/AI.Toolbox_1.1.7_amd64.AppImage"
        ));
        // `/usrx` must not match the `/usr/` prefix.
        assert!(!is_deb_install_path("/usrx/bin/ai-toolbox"));
        // Windows paths never match.
        assert!(!is_deb_install_path(
            "C:\\Program Files\\AI Toolbox\\ai-toolbox.exe"
        ));
    }

    #[test]
    fn detects_custom_scoop_roots_without_matching_adjacent_directories() {
        let roots = vec![r"D:\Tools\".to_string(), "E:/Global Packages".to_string()];
        assert!(is_scoop_install_path(
            r"\\?\D:\Tools\apps\ai-toolbox\current\ai-toolbox.exe",
            &roots
        ));
        assert!(is_scoop_install_path(
            "E:/Global Packages/apps/ai-toolbox/1.1.4/ai-toolbox.exe",
            &roots
        ));
        assert!(!is_scoop_install_path(
            r"D:\Tools-old\apps\ai-toolbox\ai-toolbox.exe",
            &roots
        ));
        assert!(!is_scoop_install_path(
            r"D:\Tools\apps-backup\ai-toolbox.exe",
            &roots
        ));
        assert!(is_scoop_install_path(
            r"\\?\UNC\server\tools\apps\ai-toolbox\current\ai-toolbox.exe",
            &[r"\\server\tools".to_string()],
        ));
    }

    /// The rolling beta timeline every channel decision depends on: a beta
    /// outranks the older stable, a shipped stable outranks its own betas,
    /// and a same-day rebuild outranks the earlier build by stamp.
    #[test]
    fn semver_comparison_covers_the_rolling_beta_timeline() {
        use super::compare_versions as cmp;

        // Plain core ordering still decides first.
        assert_eq!(cmp("1.2.1-beta.261024a", "1.2.0"), 1);
        assert_eq!(cmp("1.2.0", "1.2.1-beta.261024a"), -1);
        // A shipped stable supersedes its own betas: no prerelease wins ties.
        assert_eq!(cmp("1.2.1", "1.2.1-beta.261025b"), 1);
        assert_eq!(cmp("1.2.1-beta.261025b", "1.2.1"), -1);
        // Same base, later stamp wins (ASCII keeps dictionary order equal to
        // chronological order across days, months, and years).
        assert_eq!(cmp("1.2.1-beta.261024b", "1.2.1-beta.261024a"), 1);
        assert_eq!(cmp("1.2.1-beta.261024z", "1.2.1-beta.261024a"), 1);
        assert_eq!(cmp("1.2.1-beta.261024za", "1.2.1-beta.261024z"), 1);
        assert_eq!(cmp("1.2.1-beta.261025a", "1.2.1-beta.261024z"), 1);
        assert_eq!(cmp("1.2.1-beta.261101a", "1.2.1-beta.261031a"), 1);
        assert_eq!(cmp("1.2.2-beta.270301a", "1.2.1-beta.261231z"), 1);
        // Equal is equal.
        assert_eq!(cmp("1.2.1-beta.261024a", "1.2.1-beta.261024a"), 0);
        assert_eq!(cmp("1.2.0", "1.2.0"), 0);
        // A newer core on the beta side still loses to a newer stable core.
        assert_eq!(cmp("1.2.2-beta.261024a", "1.2.3"), -1);
        // The `v` prefix and stray whitespace are tolerated.
        assert_eq!(cmp("v1.2.1", " 1.2.0 "), 1);
    }

    #[test]
    fn normalizes_update_github_mirror_and_rejects_insecure_schemes() {
        use super::normalize_update_github_mirror as norm;

        assert_eq!(norm("").unwrap(), "");
        assert_eq!(norm("   ").unwrap(), "");
        assert_eq!(norm("gh-proxy.com").unwrap(), "https://gh-proxy.com");
        assert_eq!(norm("https://gh-proxy.org///").unwrap(), "https://gh-proxy.org");
        assert_eq!(
            norm("https://mirror.example/proxy?url=").unwrap(),
            "https://mirror.example/proxy?url="
        );
        assert_eq!(
            norm("https://mirror.example/fetch/{url}").unwrap(),
            "https://mirror.example/fetch/{url}"
        );
        assert_eq!(
            norm("https://mirror.example/fetch?target={encodedUrl}").unwrap(),
            "https://mirror.example/fetch?target={encodedUrl}"
        );

        assert!(norm("http://gh-proxy.com").is_err());
        assert!(norm("ftp://gh-proxy.com").is_err());
        assert!(norm("https://").is_err());
        assert!(norm("not a valid url").is_err());
    }

    #[test]
    fn applies_update_github_mirror_across_supported_formats() {
        use super::apply_update_github_mirror as apply;

        let target = "https://github.com/coulsontl/ai-toolbox/releases/latest/download/latest.json";

        assert_eq!(apply(target, ""), target);
        assert_eq!(
            apply(target, "https://gh-proxy.com"),
            format!("https://gh-proxy.com/{target}")
        );
        assert_eq!(
            apply(target, "https://gh-proxy.com/"),
            format!("https://gh-proxy.com/{target}")
        );
        // Avoid double-prefixing if target already carries the mirror.
        assert_eq!(
            apply(&format!("https://gh-proxy.com/{target}"), "https://gh-proxy.com"),
            format!("https://gh-proxy.com/{target}")
        );
        assert_eq!(
            apply(target, "https://mirror.example/get/{url}"),
            format!("https://mirror.example/get/{target}")
        );
        assert_eq!(
            apply(target, "https://mirror.example/get?u={encodedUrl}"),
            "https://mirror.example/get?u=https%3A%2F%2Fgithub.com%2Fcoulsontl%2Fai-toolbox%2Freleases%2Flatest%2Fdownload%2Flatest.json"
        );
        assert_eq!(
            apply(target, "https://mirror.example/?url="),
            "https://mirror.example/?url=https%3A%2F%2Fgithub.com%2Fcoulsontl%2Fai-toolbox%2Freleases%2Flatest%2Fdownload%2Flatest.json"
        );
    }

    const APP_NAME: &str = "AI Toolbox";
    const CURRENT_VERSION: &str = "1.2.8";

    fn installer_dir(
        temp_dir: &std::path::Path,
        version: &str,
        random: &str,
        extension: &str,
    ) -> std::path::PathBuf {
        let dir = temp_dir.join(format!("{APP_NAME}-{version}-updater-{random}"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{APP_NAME}-{version}-installer.{extension}")),
            b"installer",
        )
        .unwrap();
        dir
    }

    #[test]
    fn leftover_installer_version_matches_only_updater_directory_pattern() {
        assert_eq!(
            leftover_installer_version("AI Toolbox-1.2.8-updater-VJUvlP", APP_NAME),
            Some("1.2.8")
        );
        assert_eq!(
            leftover_installer_version("AI Toolbox-1.2.9-beta.261228a-updater-a1B2c3", APP_NAME),
            Some("1.2.9-beta.261228a")
        );
        assert_eq!(
            leftover_installer_version("AI Toolbox-1.2.8-updater-VJUvlPx", APP_NAME),
            None
        );
        assert_eq!(
            leftover_installer_version("AI Toolbox-1.2.8-updater-VJU_lP", APP_NAME),
            None
        );
        assert_eq!(
            leftover_installer_version("AI Toolbox-1.2.8-updater-", APP_NAME),
            None
        );
        assert_eq!(
            leftover_installer_version("AI Toolbox Dev-1.2.8-updater-VJUvlP", APP_NAME),
            None
        );
        assert_eq!(
            leftover_installer_version("Other-1.2.8-updater-VJUvlP", APP_NAME),
            None
        );
    }

    #[test]
    fn leftover_installers_up_to_the_running_version_are_removed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let old_msi = installer_dir(temp_dir.path(), "1.2.6", "VJUvlP", "msi");
        let same_nsis = installer_dir(temp_dir.path(), "1.2.8", "a1B2c3", "exe");
        let current_msi = installer_dir(temp_dir.path(), "1.2.8", "D3iWSF", "msi");
        let newer = installer_dir(temp_dir.path(), "1.2.9", "qXobOZ", "msi");
        // Last run deleted the installer but failed to remove the directory.
        let empty = temp_dir
            .path()
            .join(format!("{APP_NAME}-1.2.7-updater-qXobOZ"));
        std::fs::create_dir(&empty).unwrap();

        assert_eq!(
            remove_leftover_installers(temp_dir.path(), APP_NAME, CURRENT_VERSION),
            4
        );

        for dir in [old_msi, same_nsis, current_msi, empty] {
            assert!(!dir.exists(), "{} should be gone", dir.display());
        }
        assert!(newer
            .join(format!("{APP_NAME}-1.2.9-installer.msi"))
            .is_file());
    }

    #[test]
    fn leftover_cleanup_respects_prerelease_version_order() {
        let temp_dir = tempfile::tempdir().unwrap();
        let older_beta = installer_dir(temp_dir.path(), "1.2.9-beta.261227a", "abc123", "exe");
        let same_beta = installer_dir(temp_dir.path(), "1.2.9-beta.261228a", "def456", "msi");
        let newer_beta = installer_dir(temp_dir.path(), "1.2.9-beta.261229a", "ghi789", "exe");
        let older_stable = installer_dir(temp_dir.path(), "1.2.8", "jkl012", "exe");

        assert_eq!(
            remove_leftover_installers(temp_dir.path(), APP_NAME, "1.2.9-beta.261228a"),
            3,
            "older beta, same beta and older stable should be removed"
        );
        assert!(!older_beta.exists());
        assert!(!same_beta.exists());
        assert!(!older_stable.exists());
        assert!(newer_beta
            .join(format!("{APP_NAME}-1.2.9-beta.261229a-installer.exe"))
            .is_file());
    }

    #[test]
    fn leftover_cleanup_leaves_everything_else_in_temp_alone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let lookalikes = [
            "AI Toolbox-1.2.8-updater-VJUvlPx",
            "AI Toolbox-1.2.8-updater-VJU_lP",
            "AI Toolbox-1.2.8-updater-",
            "AI Toolbox-1.2-updater-VJUvlP",
            "AI Toolbox-1.2.8-beta..x-updater-VJUvlP",
            "AI Toolbox-1.2.8-+bad-updater-VJUvlP",
            "AI Toolbox-+1.2.8-updater-VJUvlP",
            "AI Toolbox-backup-updater-VJUvlP",
            "AI Toolbox Dev-1.2.8-updater-VJUvlP",
            "Other-1.2.8-updater-VJUvlP",
            "claude-lsremote-1gRfnh",
        ];
        for name in lookalikes {
            std::fs::create_dir(temp_dir.path().join(name)).unwrap();
        }
        let same_name_file = temp_dir.path().join("AI Toolbox-1.2.8-updater-fIlEpA");
        std::fs::write(&same_name_file, b"file").unwrap();
        // Matching name, but with an extra user file inside: only the
        // expected installer is deleted and the directory stays.
        let shared = installer_dir(temp_dir.path(), "1.2.8", "VJUvlP", "msi");
        std::fs::write(shared.join("notes.txt"), b"mine").unwrap();

        assert_eq!(
            remove_leftover_installers(temp_dir.path(), APP_NAME, CURRENT_VERSION),
            0
        );

        for name in lookalikes {
            assert!(
                temp_dir.path().join(name).is_dir(),
                "{name} should stay untouched"
            );
        }
        assert!(same_name_file.is_file());
        assert!(shared.join("notes.txt").is_file());
        assert!(!shared
            .join(format!("{APP_NAME}-1.2.8-installer.msi"))
            .exists());
    }
}
