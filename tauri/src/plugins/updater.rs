//! Plugin update checks and application.
//!
//! The updater deliberately reuses the existing install path
//! (`installer::update_git_plugin` / `installer::install_plugin`) and the
//! lightweight version lookups (`market::fetch_npm_latest_version` and the raw
//! GitHub `HEAD/package.json` probe) so a plugin update behaves exactly like a
//! fresh install followed by restoring the user-owned record fields. All
//! package mutations are serialized by `PluginManager::update_lock`.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::update_mirror::apply_update_github_mirror;

use super::commands;
use super::dist;
use super::git_plugin::{self, BeforeReplaceHook};
use super::installer::{self, verify_updated_version};
use super::market;
use super::store;
use super::types::{InstalledPluginRecord, PluginSettings};
use super::version::is_newer_version;
use super::PluginManagerState;

const STATUS_UP_TO_DATE: &str = "up_to_date";
const STATUS_AVAILABLE: &str = "available";
const STATUS_UPDATED: &str = "updated";
const STATUS_SKIPPED: &str = "skipped";
const STATUS_FAILED: &str = "failed";

const SKIP_LOCAL: &str = "Local plugins are not updated automatically";
const SKIP_PINNED: &str = "The plugin version is pinned in its spec";
const SKIP_NO_PACKAGE: &str = "The plugin has no npm package name";
const SKIP_NON_GITHUB_GIT: &str =
    "Only GitHub plugin sources can be checked for updates; refresh this Git source with a single-plugin update";
const SKIP_UNSUPPORTED: &str = "Unsupported plugin source";

/// Timeout for the raw GitHub `package.json` probe.
const GITHUB_PACKAGE_JSON_TIMEOUT_SECS: u64 = 10;
/// Streaming cap for one `HEAD/package.json` response. A plugin manifest is a
/// few kilobytes; anything larger is a misconfigured mirror or hostile server.
const MAX_GITHUB_PACKAGE_JSON_BYTES: usize = 1024 * 1024;

/// Where the version an update targets came from. A package the npm registry
/// does not carry is installed straight from the official dist branch instead
/// of repeating the npm request the check already saw fail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LatestVersionSource {
    Npm,
    Dist,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdateItem {
    pub plugin_id: String,
    pub package_name: String,
    pub display_name: String,
    pub current_version: String,
    pub latest_version: String,
    /// `up_to_date` | `available` | `updated` | `skipped` | `failed`.
    pub status: String,
    /// Skip reason, error text, or a short success note.
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdateSummary {
    pub checked_at: String,
    pub updated_count: usize,
    pub available_count: usize,
    pub failed_count: usize,
    pub items: Vec<PluginUpdateItem>,
}

/// Whether an npm spec pins a concrete version or dist-tag.
///
/// `pkg`, `pkg@latest` and `@scope/pkg` are updatable; `pkg@1.2.3`,
/// `pkg@^1.0.0`, `pkg@beta` and `@scope/pkg@1.2.3` are pinned and must never
/// be updated (installing latest and restoring the pinned spec would leave the
/// disk and the record permanently inconsistent).
fn is_pinned_npm_spec(spec: &str) -> bool {
    let (_, version) = installer::split_npm_spec(spec.trim());
    match version {
        Some(version) => {
            let version = version.trim();
            !version.is_empty() && !version.eq_ignore_ascii_case("latest")
        }
        None => false,
    }
}

/// Whether a GitHub spec pins a branch, tag or commit with `#ref`.
///
/// A `#ref` is treated like an npm `@version`: the plugin is pinned and update
/// checks must skip it instead of silently moving the user off the ref.
fn is_pinned_github_spec(spec: &str) -> bool {
    matches!(
        installer::parse_source(spec),
        Ok(installer::PluginSource::Github { spec, .. }) if spec.contains('#')
    )
}

/// The `(owner, repo)` of an unpinned `PluginSource::Github` spec.
///
/// Returns `None` for pinned `#ref` specs and for non-GitHub git sources, which
/// have no GitHub raw `package.json` to read a version from.
fn unpinned_github_repo(spec: &str) -> Option<(String, String)> {
    match installer::parse_source(spec) {
        Ok(installer::PluginSource::Github { spec, owner, repo }) if !spec.contains('#') => {
            Some((owner, repo))
        }
        _ => None,
    }
}

/// Whether a Git subdirectory spec pins a commit SHA in its `#ref`.
///
/// Branch and tag refs are tracked and update when the remote moves; a commit
/// SHA (7 to 64 hex digits, same rule as Magpie's `hexSHA`) is immutable and
/// skipped like an npm version pin.
fn is_pinned_git_subdir_spec(spec: &str) -> bool {
    match installer::parse_source(spec) {
        Ok(installer::PluginSource::GitSubdir {
            reference: Some(reference),
            ..
        }) => git_plugin::is_hex_commit_sha(&reference),
        _ => false,
    }
}

pub(super) fn auto_update_candidates(
    records: &[InstalledPluginRecord],
) -> Vec<&InstalledPluginRecord> {
    records
        .iter()
        .filter(|record| {
            record.enabled
                && ((record.source_type == "npm"
                    && !record.package_name.trim().is_empty()
                    && !is_pinned_npm_spec(&record.spec))
                    || (record.source_type == "github"
                        && unpinned_github_repo(&record.spec).is_some())
                    || (record.source_type == "git"
                        && !is_pinned_git_subdir_spec(&record.spec)))
        })
        .collect()
}

pub(super) fn auto_update_due(settings: &PluginSettings, now: DateTime<Utc>) -> bool {
    if !settings.auto_update_enabled {
        return false;
    }
    let Some(last) = settings
        .last_auto_update_check_at
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(last) else {
        return true;
    };
    let interval_hours = settings.auto_update_interval_hours.clamp(1, 720) as i64;
    now.signed_duration_since(last.with_timezone(&Utc)) >= Duration::hours(interval_hours)
}

/// How one unpinned GitHub record should be handled for a fresh remote
/// `package.json` version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GithubUpdateDecision {
    UpToDate,
    Available,
    ReinstallFromSource,
    Update,
}

fn github_update_decision(
    current_version: &str,
    latest_version: &str,
    apply: bool,
    single_plugin: bool,
) -> GithubUpdateDecision {
    if is_newer_version(current_version, latest_version) {
        if apply {
            GithubUpdateDecision::Update
        } else {
            GithubUpdateDecision::Available
        }
    } else if apply && single_plugin {
        // An explicit single-plugin refresh also reinstalls an up-to-date
        // plugin, so edits made without bumping `version` still take effect.
        GithubUpdateDecision::ReinstallFromSource
    } else {
        GithubUpdateDecision::UpToDate
    }
}

enum GithubProbeError {
    Retryable(String),
    Fatal(String),
}

fn classify_github_probe_error(safe_url: &str, error: reqwest::Error) -> GithubProbeError {
    let retryable = dist::is_retryable_reqwest_error(&error);
    let message = format!(
        "GitHub package.json request for {safe_url} failed: {}",
        dist::format_reqwest_error(&error.without_url())
    );
    if retryable {
        GithubProbeError::Retryable(message)
    } else {
        GithubProbeError::Fatal(message)
    }
}

/// Read the `version` field of
/// `https://raw.githubusercontent.com/{owner}/{repo}/HEAD/package.json`.
async fn fetch_github_latest_version(
    client: &Client,
    owner: &str,
    repo: &str,
    mirror: Option<&str>,
) -> Result<String, String> {
    let direct_url = format!("https://raw.githubusercontent.com/{owner}/{repo}/HEAD/package.json");
    fetch_github_latest_version_from(
        client,
        &direct_url,
        mirror,
        &dist::default_retry_delays(),
    )
    .await
}

/// Same as [`fetch_github_latest_version`] with an explicit direct URL and
/// retry delays, so tests can exercise it against a loopback server.
async fn fetch_github_latest_version_from(
    client: &Client,
    direct_url: &str,
    mirror: Option<&str>,
    retry_delays: &[std::time::Duration],
) -> Result<String, String> {
    match fetch_github_package_json_with_retries(client, direct_url, retry_delays).await {
        Ok(version) => Ok(version),
        Err(direct_error) => {
            let Some(mirror) = mirror.map(str::trim).filter(|mirror| !mirror.is_empty()) else {
                return Err(direct_error);
            };
            let mirror_url = apply_update_github_mirror(direct_url, mirror);
            log::info!(
                "Falling back to the configured GitHub mirror for {}: {}",
                dist::redact_url_userinfo(direct_url),
                dist::redact_url_userinfo(&mirror_url)
            );
            let mirror_retry_delays = &retry_delays[..retry_delays.len().min(1)];
            match fetch_github_package_json_with_retries(
                client,
                &mirror_url,
                mirror_retry_delays,
            )
            .await
            {
                Ok(version) => Ok(version),
                Err(mirror_error) => Err(format!(
                    "{direct_error}. The configured GitHub mirror also failed: {mirror_error}"
                )),
            }
        }
    }
}

async fn fetch_github_package_json_with_retries(
    client: &Client,
    url: &str,
    retry_delays: &[std::time::Duration],
) -> Result<String, String> {
    let attempts = retry_delays.len() + 1;
    let mut last_error = String::new();
    for attempt in 0..attempts {
        match fetch_github_package_json_once(client, url).await {
            Ok(version) => return Ok(version),
            Err(GithubProbeError::Fatal(error)) => return Err(error),
            Err(GithubProbeError::Retryable(error)) => {
                last_error = error;
                if attempt + 1 < attempts {
                    tokio::time::sleep(retry_delays[attempt]).await;
                }
            }
        }
    }
    Err(last_error)
}

async fn fetch_github_package_json_once(
    client: &Client,
    url: &str,
) -> Result<String, GithubProbeError> {
    let safe_url = dist::redact_url_userinfo(url);
    let response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(
            GITHUB_PACKAGE_JSON_TIMEOUT_SECS,
        ))
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "ai-toolbox")
        .send()
        .await
        .map_err(|error| classify_github_probe_error(&safe_url, error))?;

    let status = response.status();
    if !status.is_success() {
        let message = format!("GitHub package.json {safe_url} returned HTTP {status}");
        return Err(if dist::is_retryable_http_status(status) {
            GithubProbeError::Retryable(message)
        } else {
            GithubProbeError::Fatal(message)
        });
    }
    if let Some(length) = response.content_length() {
        if length > MAX_GITHUB_PACKAGE_JSON_BYTES as u64 {
            return Err(GithubProbeError::Fatal(format!(
                "GitHub package.json {safe_url} is {length} bytes; the limit is {MAX_GITHUB_PACKAGE_JSON_BYTES}"
            )));
        }
    }

    let mut response = response;
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > MAX_GITHUB_PACKAGE_JSON_BYTES {
                    return Err(GithubProbeError::Fatal(format!(
                        "GitHub package.json {safe_url} exceeded the {MAX_GITHUB_PACKAGE_JSON_BYTES}-byte limit"
                    )));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(error) => return Err(classify_github_probe_error(&safe_url, error)),
        }
    }

    let value: Value = serde_json::from_slice(&body).map_err(|error| {
        GithubProbeError::Fatal(format!(
            "GitHub package.json {safe_url} is invalid JSON: {error}"
        ))
    })?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if version.is_empty() {
        return Err(GithubProbeError::Fatal(format!(
            "GitHub package.json {safe_url} has no version"
        )));
    }
    Ok(version.to_string())
}

/// Restore the fields the user owns after `install_plugin` rewrites the record.
///
/// `install_plugin` itself preserves enabled/options when the reinstall is
/// "clean", but it always writes `pkg@latest` as the spec and may prefer the
/// new package's default options. Restoring explicitly keeps the user's spec,
/// options, enabled switch, install time and market origin intact.
fn restore_user_owned_fields(
    updated: &mut InstalledPluginRecord,
    original: &InstalledPluginRecord,
) {
    updated.spec = original.spec.clone();
    updated.options = original.options.clone();
    updated.enabled = original.enabled;
    updated.installed_at = original.installed_at.clone();
    updated.market_id = original.market_id.clone();
    // The user owns the middleware order; an update must never reset it.
    updated.sort_order = original.sort_order;
}

fn base_item(record: &InstalledPluginRecord) -> PluginUpdateItem {
    let display_name = if !record.display_name.trim().is_empty() {
        record.display_name.clone()
    } else if !record.package_name.trim().is_empty() {
        record.package_name.clone()
    } else {
        record.id.clone()
    };
    PluginUpdateItem {
        plugin_id: record.id.clone(),
        package_name: record.package_name.clone(),
        display_name,
        current_version: record.version.clone(),
        latest_version: String::new(),
        status: String::new(),
        message: String::new(),
    }
}

fn skipped_item(record: &InstalledPluginRecord, message: &str) -> PluginUpdateItem {
    PluginUpdateItem {
        status: STATUS_SKIPPED.to_string(),
        message: message.to_string(),
        ..base_item(record)
    }
}

fn failed_item(
    record: &InstalledPluginRecord,
    latest_version: &str,
    message: &str,
) -> PluginUpdateItem {
    PluginUpdateItem {
        latest_version: latest_version.to_string(),
        status: STATUS_FAILED.to_string(),
        message: message.to_string(),
        ..base_item(record)
    }
}

fn updated_item(
    record: &InstalledPluginRecord,
    saved: &InstalledPluginRecord,
    message: &str,
) -> PluginUpdateItem {
    PluginUpdateItem {
        latest_version: saved.version.clone(),
        status: STATUS_UPDATED.to_string(),
        message: message.to_string(),
        ..base_item(record)
    }
}

/// Manual/desktop entry. Full checks record `lastAutoUpdateCheckAt`; a single
/// plugin check does not.
pub async fn check_and_update_plugins(
    manager: &PluginManagerState,
    plugin_id: Option<&str>,
    apply: bool,
    manual: bool,
) -> Result<PluginUpdateSummary, String> {
    let _guard = manager.update_lock.lock().await;
    check_and_update_plugins_locked(manager, plugin_id, apply, manual, true).await
}

/// L0 check-only entry used by the Control API. It never writes settings.
pub async fn check_plugins_read_only(
    manager: &PluginManagerState,
    plugin_id: Option<&str>,
) -> Result<PluginUpdateSummary, String> {
    let _guard = manager.update_lock.lock().await;
    check_and_update_plugins_locked(manager, plugin_id, false, true, false).await
}

/// The caller must hold `manager.update_lock`.
pub(super) async fn check_and_update_plugins_locked(
    manager: &PluginManagerState,
    plugin_id: Option<&str>,
    apply: bool,
    manual: bool,
    record_check_time: bool,
) -> Result<PluginUpdateSummary, String> {
    let settings = store::get_plugin_settings(manager.db())?;
    let records = store::list_installed_plugins(manager.db())?;
    let github_mirror = dist::configured_github_mirror(manager.db());
    let checked_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);

    let targets: Vec<&InstalledPluginRecord> = if !manual {
        auto_update_candidates(&records)
    } else if let Some(id) = plugin_id {
        let record = records
            .iter()
            .find(|record| record.id == id)
            .ok_or_else(|| format!("Plugin '{id}' is not installed"))?;
        vec![record]
    } else {
        records.iter().collect()
    };

    let needs_http = targets
        .iter()
        .any(|record| matches!(record.source_type.as_str(), "npm" | "github"));
    let client = if needs_http {
        Some(manager.http_client().await?)
    } else {
        None
    };

    let mut items = Vec::with_capacity(targets.len());
    // Load the dist index at most once per check, and only if a package
    // actually needs the fallback. A failed refresh then costs one timeout,
    // not one per installed package.
    let mut dist_index: Option<Result<dist::LoadedDistIndex, String>> = None;
    for record in targets {
        if record.source_type == "local" {
            items.push(skipped_item(record, SKIP_LOCAL));
            continue;
        }
        if record.source_type == "npm" {
            if record.package_name.trim().is_empty() {
                items.push(skipped_item(record, SKIP_NO_PACKAGE));
                continue;
            }
            if is_pinned_npm_spec(&record.spec) {
                items.push(skipped_item(record, SKIP_PINNED));
                continue;
            }
        }

        match record.source_type.as_str() {
            "npm" => {
                let Some(client) = client.as_ref() else {
                    items.push(failed_item(
                        record,
                        "",
                        "The npm HTTP client is unavailable",
                    ));
                    continue;
                };
                let (latest, latest_source) = match market::fetch_npm_latest_version(
                    client,
                    &settings.npm_registry,
                    &record.package_name,
                )
                .await
                {
                    Ok(latest) => (latest, LatestVersionSource::Npm),
                    Err(npm_error) => {
                        if !dist::is_dist_package(&record.package_name) {
                            record_failure(manager, record, &npm_error);
                            items.push(failed_item(record, "", &npm_error));
                            continue;
                        }
                        if dist_index.is_none() {
                            dist_index = Some(
                                dist::load_index_with_mirror(
                                    client,
                                    manager.paths(),
                                    github_mirror.as_deref(),
                                )
                                .await,
                            );
                        }
                        match dist_index
                            .as_ref()
                            .expect("the dist index was loaded above")
                        {
                            Ok(loaded) => match loaded.index.latest_version(&record.package_name) {
                                Some(latest) => (latest, LatestVersionSource::Dist),
                                None => {
                                    let error = format!(
                                        "{npm_error}; the official Magpie dist branch publishes no version for {}",
                                        record.package_name
                                    );
                                    record_failure(manager, record, &error);
                                    items.push(failed_item(record, "", &error));
                                    continue;
                                }
                            },
                            Err(dist_error) => {
                                let error = format!(
                                    "{npm_error}; the official Magpie dist index also failed: {dist_error}"
                                );
                                record_failure(manager, record, &error);
                                items.push(failed_item(record, "", &error));
                                continue;
                            }
                        }
                    }
                };

                if !is_newer_version(&record.version, &latest) {
                    items.push(PluginUpdateItem {
                        latest_version: latest,
                        status: STATUS_UP_TO_DATE.to_string(),
                        ..base_item(record)
                    });
                    continue;
                }
                if !apply {
                    items.push(PluginUpdateItem {
                        latest_version: latest,
                        status: STATUS_AVAILABLE.to_string(),
                        ..base_item(record)
                    });
                    continue;
                }

                match apply_npm_update(manager, record, Some(client), &latest, latest_source).await
                {
                    Ok(saved) => items.push(PluginUpdateItem {
                        latest_version: saved.version.clone(),
                        status: STATUS_UPDATED.to_string(),
                        ..base_item(record)
                    }),
                    Err(error) => {
                        record_failure(manager, record, &error);
                        items.push(failed_item(record, &latest, &error));
                    }
                }
            }
            "github" => match installer::parse_source(&record.spec) {
                Ok(installer::PluginSource::Github { spec, owner, repo }) => {
                    if is_pinned_github_spec(&spec) {
                        items.push(skipped_item(record, SKIP_PINNED));
                        continue;
                    }
                    let Some(client) = client.as_ref() else {
                        items.push(failed_item(
                            record,
                            "",
                            "The GitHub HTTP client is unavailable",
                        ));
                        continue;
                    };
                    let latest = match fetch_github_latest_version(
                        client,
                        &owner,
                        &repo,
                        github_mirror.as_deref(),
                    )
                    .await
                    {
                        Ok(latest) => latest,
                        Err(error) => {
                            record_failure(manager, record, &error);
                            items.push(failed_item(record, "", &error));
                            continue;
                        }
                    };
                    match github_update_decision(
                        &record.version,
                        &latest,
                        apply,
                        plugin_id.is_some(),
                    ) {
                        GithubUpdateDecision::UpToDate => items.push(PluginUpdateItem {
                            latest_version: latest,
                            status: STATUS_UP_TO_DATE.to_string(),
                            ..base_item(record)
                        }),
                        GithubUpdateDecision::Available => items.push(PluginUpdateItem {
                            latest_version: latest,
                            status: STATUS_AVAILABLE.to_string(),
                            ..base_item(record)
                        }),
                        GithubUpdateDecision::ReinstallFromSource => {
                            match apply_github_update(manager, record, None).await {
                                Ok(saved) => items.push(updated_item(
                                    record,
                                    &saved,
                                    "Reinstalled from source",
                                )),
                                Err(error) => {
                                    record_failure(manager, record, &error);
                                    items.push(failed_item(record, &latest, &error));
                                }
                            }
                        }
                        GithubUpdateDecision::Update => {
                            match apply_github_update(manager, record, Some(&latest)).await {
                                Ok(saved) => items.push(updated_item(record, &saved, "")),
                                Err(error) => {
                                    record_failure(manager, record, &error);
                                    items.push(failed_item(record, &latest, &error));
                                }
                            }
                        }
                    }
                }
                Ok(installer::PluginSource::Git { .. }) => {
                    if !(apply && plugin_id.is_some()) {
                        items.push(skipped_item(record, SKIP_NON_GITHUB_GIT));
                        continue;
                    }
                    match apply_github_update(manager, record, None).await {
                        Ok(saved) => {
                            items.push(updated_item(record, &saved, "Reinstalled from source"))
                        }
                        Err(error) => {
                            record_failure(manager, record, &error);
                            items.push(failed_item(record, "", &error));
                        }
                    }
                }
                Ok(_) => items.push(skipped_item(record, SKIP_UNSUPPORTED)),
                Err(error) => {
                    record_failure(manager, record, &error);
                    items.push(failed_item(record, "", &error));
                }
            },
            "git" => match installer::parse_source(&record.spec) {
                Ok(installer::PluginSource::GitSubdir {
                    clone_url,
                    reference,
                    ..
                }) => {
                    if is_pinned_git_subdir_spec(&record.spec) {
                        items.push(skipped_item(record, SKIP_PINNED));
                        continue;
                    }
                    let proxy_url = match manager.proxy_url().await {
                        Ok(value) if !value.trim().is_empty() => Some(value),
                        Ok(_) => None,
                        Err(_) => {
                            // Do not echo the underlying error: proxy URLs may
                            // contain credentials.
                            log::warn!(
                                "Failed to resolve the plugin proxy URL for Git checks; using a direct connection"
                            );
                            None
                        }
                    };
                    let latest_commit = match git_plugin::ls_remote_commit(
                        &clone_url,
                        reference.as_deref(),
                        proxy_url.as_deref(),
                    )
                    .await
                    {
                        Ok(commit) => commit,
                        Err(error) => {
                            record_failure(manager, record, &error);
                            items.push(failed_item(record, "", &error));
                            continue;
                        }
                    };
                    let latest_short = git_plugin::short_commit(&latest_commit);
                    let local_commit = git_plugin::read_git_plugin_meta(&installer::plugin_target_path(
                        manager.paths(),
                        record,
                    ))
                    .map(|meta| meta.commit_sha)
                    .unwrap_or_default();
                    if git_plugin::same_commit(&local_commit, &latest_commit) {
                        if apply && plugin_id.is_some() {
                            match apply_git_subdir_update(
                                manager,
                                record,
                                proxy_url.as_deref(),
                            )
                            .await
                            {
                                Ok(saved) => items.push(updated_item(
                                    record,
                                    &saved,
                                    "Reinstalled from source",
                                )),
                                Err(error) => {
                                    record_failure(manager, record, &error);
                                    items.push(failed_item(record, &latest_short, &error));
                                }
                            }
                        } else {
                            items.push(PluginUpdateItem {
                                latest_version: record.version.clone(),
                                status: STATUS_UP_TO_DATE.to_string(),
                                ..base_item(record)
                            });
                        }
                        continue;
                    }
                    if !apply {
                        items.push(PluginUpdateItem {
                            latest_version: latest_short,
                            status: STATUS_AVAILABLE.to_string(),
                            ..base_item(record)
                        });
                        continue;
                    }
                    match apply_git_subdir_update(manager, record, proxy_url.as_deref()).await {
                        Ok(saved) => items.push(updated_item(record, &saved, "")),
                        Err(error) => {
                            record_failure(manager, record, &error);
                            items.push(failed_item(record, &latest_short, &error));
                        }
                    }
                }
                Ok(_) => items.push(skipped_item(record, SKIP_UNSUPPORTED)),
                Err(error) => {
                    record_failure(manager, record, &error);
                    items.push(failed_item(record, "", &error));
                }
            },
            _ => items.push(skipped_item(record, SKIP_UNSUPPORTED)),
        }
    }

    let updated_count = items
        .iter()
        .filter(|item| item.status == STATUS_UPDATED)
        .count();
    let available_count = items
        .iter()
        .filter(|item| item.status == STATUS_AVAILABLE)
        .count();
    let failed_count = items
        .iter()
        .filter(|item| item.status == STATUS_FAILED)
        .count();

    if updated_count > 0 {
        commands::reload_runtimes(manager).await;
    }

    if record_check_time && plugin_id.is_none() {
        if let Err(error) = store::set_last_auto_update_check_at(manager.db(), &checked_at) {
            log::warn!("failed to record the plugin update check time: {error}");
        }
    }

    Ok(PluginUpdateSummary {
        checked_at,
        updated_count,
        available_count,
        failed_count,
        items,
    })
}

async fn apply_npm_update(
    manager: &PluginManagerState,
    original: &InstalledPluginRecord,
    client: Option<&reqwest::Client>,
    latest_version: &str,
    source: LatestVersionSource,
) -> Result<InstalledPluginRecord, String> {
    let installed = match source {
        // Install the exact version the check found, not `@latest`: a registry
        // that answers a second time with a newer version would otherwise
        // install something the user was never shown.
        LatestVersionSource::Npm => {
            installer::install_plugin(
                manager.db(),
                manager.paths(),
                manager.bun(),
                client,
                &format!("{}@{latest_version}", original.package_name),
                original.market_id.clone(),
            )
            .await?
        }
        LatestVersionSource::Dist => {
            let client = client.ok_or_else(|| "The npm HTTP client is unavailable".to_string())?;
            installer::install_plugin_from_dist(
                manager.db(),
                manager.paths(),
                manager.bun(),
                client,
                &original.package_name,
                latest_version,
                original.market_id.clone(),
            )
            .await?
        }
    };

    if let Err(error) = verify_updated_version(&installed.version, latest_version) {
        // `install_plugin` already wrote the new record. The copy on disk is
        // still the old one, so put the original record back: keeping the new
        // one would show a version the plugin does not have.
        if let Err(restore_error) = store::upsert_installed_plugin(manager.db(), original) {
            log::warn!(
                "Failed to restore the plugin record of {} after a failed update: {restore_error}",
                original.id
            );
        }
        return Err(error);
    }

    let mut restored = installed;
    restore_user_owned_fields(&mut restored, original);
    store::upsert_installed_plugin(manager.db(), &restored)
}

async fn apply_github_update(
    manager: &PluginManagerState,
    original: &InstalledPluginRecord,
    expected_version: Option<&str>,
) -> Result<InstalledPluginRecord, String> {
    let installed = installer::update_git_plugin(
        manager.db(),
        manager.paths(),
        manager.bun(),
        original,
        expected_version,
    )
    .await?;
    let mut restored = installed;
    restore_user_owned_fields(&mut restored, original);
    store::upsert_installed_plugin(manager.db(), &restored)
}

async fn apply_git_subdir_update(
    manager: &PluginManagerState,
    original: &InstalledPluginRecord,
    proxy_url: Option<&str>,
) -> Result<InstalledPluginRecord, String> {
    let hook_manager = manager.clone();
    let hook_plugin_id = original.id.clone();
    let before_replace: BeforeReplaceHook = std::sync::Arc::new(move |plugin_id: Option<String>| {
        let manager = hook_manager.clone();
        let fallback_plugin_id = hook_plugin_id.clone();
        Box::pin(async move {
            let plugin_id = plugin_id.unwrap_or(fallback_plugin_id);
            commands::stop_runtimes_before_plugin_replace(&manager, None, Some(&plugin_id))
                .await;
        })
    });
    let installed = installer::install_plugin_with_options(
        manager.db(),
        manager.paths(),
        manager.bun(),
        None,
        &original.spec,
        original.market_id.clone(),
        Some(before_replace),
        proxy_url,
    )
    .await?;
    let mut restored = installed;
    restore_user_owned_fields(&mut restored, original);
    store::upsert_installed_plugin(manager.db(), &restored)
}

fn record_failure(manager: &PluginManagerState, record: &InstalledPluginRecord, error: &str) {
    log::warn!("plugin update failed for {}: {error}", record.id);
    manager
        .host()
        .record_log("updater", "error", &format!("{}: {error}", record.id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::dist::test_http_server::{self, TestReply};
    use crate::plugins::git_plugin::test_support::GitRepoFixture;
    use crate::plugins::PluginManager;
    use chrono::TimeZone;
    use serde_json::json;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn record(id: &str, source: &str, spec: &str, version: &str) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            source_type: source.to_string(),
            spec: spec.to_string(),
            package_name: if source == "npm" {
                id.to_string()
            } else {
                String::new()
            },
            version: version.to_string(),
            enabled: true,
            ..InstalledPluginRecord::default()
        }
    }

    #[test]
    fn pinned_specs_are_only_versions_and_dist_tags() {
        assert!(!is_pinned_npm_spec("demo"));
        assert!(!is_pinned_npm_spec("@scope/demo"));
        assert!(!is_pinned_npm_spec("demo@latest"));
        assert!(!is_pinned_npm_spec("@scope/demo@LATEST"));
        assert!(!is_pinned_npm_spec("demo@"));

        assert!(is_pinned_npm_spec("demo@1.2.3"));
        assert!(is_pinned_npm_spec("@scope/demo@^1.0.0"));
        assert!(is_pinned_npm_spec("demo@~0.2.0"));
        assert!(is_pinned_npm_spec("demo@beta"));
    }

    #[test]
    fn github_specs_are_pinned_only_with_a_ref_and_only_github_is_probeable() {
        assert_eq!(
            unpinned_github_repo("github:owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            unpinned_github_repo("https://github.com/owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert_eq!(
            unpinned_github_repo("owner/repo"),
            Some(("owner".to_string(), "repo".to_string()))
        );
        assert!(!is_pinned_github_spec("github:owner/repo"));
        assert!(!is_pinned_github_spec("https://github.com/owner/repo"));

        for pinned in [
            "github:owner/repo#main",
            "github:owner/repo#v1.0.0",
            "https://github.com/owner/repo#main",
            "owner/repo#dev",
        ] {
            assert!(is_pinned_github_spec(pinned), "{pinned}");
            assert_eq!(unpinned_github_repo(pinned), None, "{pinned}");
        }

        for non_github in [
            "gitlab:owner/repo",
            "bitbucket:owner/repo",
            "git+https://github.com/owner/repo.git",
            "git+ssh://git@github.com/owner/repo.git",
            "git://github.com/owner/repo",
        ] {
            assert_eq!(unpinned_github_repo(non_github), None, "{non_github}");
            assert!(!is_pinned_github_spec(non_github), "{non_github}");
        }
        assert_eq!(unpinned_github_repo("npm:demo"), None);
    }

    #[test]
    fn candidates_include_enabled_unpinned_npm_and_github_records() {
        let mut records = vec![
            record("enabled", "npm", "enabled@latest", "1.0.0"),
            record("disabled", "npm", "disabled", "1.0.0"),
            record("pinned", "npm", "pinned@1.0.0", "1.0.0"),
            record("github", "github", "github:owner/repo", "1.0.0"),
            record("github-ref", "github", "github:owner/repo#main", "1.0.0"),
            record("github-tag", "github", "github:owner/repo#v1.0.0", "1.0.0"),
            record("github-disabled", "github", "github:owner/repo", "1.0.0"),
            record("gitlab", "github", "gitlab:owner/repo", "1.0.0"),
            record("git-url", "github", "git+https://github.com/owner/repo.git", "1.0.0"),
            record("local", "local", "/tmp/demo", "1.0.0"),
        ];
        records[1].enabled = false;
        records[6].enabled = false;
        let mut empty = record("empty", "npm", "empty", "1.0.0");
        empty.package_name.clear();
        records.push(empty);

        let ids: Vec<&str> = auto_update_candidates(&records)
            .into_iter()
            .map(|record| record.id.as_str())
            .collect();
        assert_eq!(ids, vec!["enabled", "github"]);
    }

    #[test]
    fn github_update_decision_compares_versions_and_allows_explicit_reinstall() {
        assert_eq!(
            github_update_decision("1.0.0", "1.1.0", false, true),
            GithubUpdateDecision::Available
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.1.0", false, false),
            GithubUpdateDecision::Available
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.1.0", true, true),
            GithubUpdateDecision::Update
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.1.0", true, false),
            GithubUpdateDecision::Update
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.0.0", false, true),
            GithubUpdateDecision::UpToDate
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.0.0", true, true),
            GithubUpdateDecision::ReinstallFromSource
        );
        assert_eq!(
            github_update_decision("1.0.0", "1.0.0", true, false),
            GithubUpdateDecision::UpToDate
        );
        assert_eq!(
            github_update_decision("1.1.0", "1.0.0", false, true),
            GithubUpdateDecision::UpToDate
        );
        assert_eq!(
            github_update_decision("1.1.0", "1.0.0", true, true),
            GithubUpdateDecision::ReinstallFromSource
        );
        assert_eq!(
            github_update_decision("1.1.0", "1.0.0", true, false),
            GithubUpdateDecision::UpToDate
        );
    }

    #[test]
    fn due_checks_respect_the_enabled_switch_and_interval() {
        let now = Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0).unwrap();
        let mut settings = PluginSettings::default();
        assert!(auto_update_due(&settings, now));

        settings.auto_update_enabled = false;
        assert!(!auto_update_due(&settings, now));

        settings.auto_update_enabled = true;
        assert!(auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some("2026-11-28T12:00:00Z".to_string());
        settings.auto_update_interval_hours = 24;
        assert!(!auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some("2026-11-27T12:00:00Z".to_string());
        assert!(auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some("not-a-date".to_string());
        assert!(auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some(String::new());
        assert!(auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some("2026-11-29T12:00:00Z".to_string());
        assert!(!auto_update_due(&settings, now));

        settings.last_auto_update_check_at = Some("2026-11-28T11:30:00Z".to_string());
        settings.auto_update_interval_hours = 0;
        assert!(!auto_update_due(&settings, now));

        settings.auto_update_interval_hours = 721;
        settings.last_auto_update_check_at = Some("2026-10-01T12:00:00Z".to_string());
        assert!(auto_update_due(&settings, now));
    }

    #[test]
    fn restoring_user_fields_keeps_the_new_package_metadata() {
        let original = InstalledPluginRecord {
            spec: "demo".to_string(),
            options: json!({ "region": "cn" }),
            enabled: false,
            installed_at: "2026-01-01T00:00:00Z".to_string(),
            market_id: Some("magpie-community".to_string()),
            version: "1.0.0".to_string(),
            ..InstalledPluginRecord::default()
        };
        let mut updated = InstalledPluginRecord {
            spec: "demo@latest".to_string(),
            options: json!({ "region": "global" }),
            enabled: true,
            installed_at: "2026-11-28T00:00:00Z".to_string(),
            market_id: None,
            version: "1.1.0".to_string(),
            display_name: "Demo".to_string(),
            ..InstalledPluginRecord::default()
        };

        restore_user_owned_fields(&mut updated, &original);

        assert_eq!(updated.spec, "demo");
        assert_eq!(updated.options, json!({ "region": "cn" }));
        assert!(!updated.enabled);
        assert_eq!(updated.installed_at, "2026-01-01T00:00:00Z");
        assert_eq!(updated.market_id.as_deref(), Some("magpie-community"));
        assert_eq!(updated.version, "1.1.0");
        assert_eq!(updated.display_name, "Demo");
    }

    #[test]
    fn an_update_must_reach_the_version_it_targeted() {
        assert!(verify_updated_version("1.1.0", "1.1.0").is_ok());
        assert!(verify_updated_version("1.2.0", "1.1.0").is_ok());

        let error = verify_updated_version("1.0.0", "1.1.0").unwrap_err();
        assert!(error.contains("still at 1.0.0"), "{error}");

        let error = verify_updated_version("", "1.1.0").unwrap_err();
        assert!(error.contains("no version"), "{error}");
    }

    #[test]
    fn summary_serializes_with_camel_case_keys() {
        let summary = PluginUpdateSummary {
            checked_at: "2026-11-28T12:00:00Z".to_string(),
            updated_count: 0,
            available_count: 0,
            failed_count: 0,
            items: vec![PluginUpdateItem {
                plugin_id: "demo".to_string(),
                package_name: "demo".to_string(),
                display_name: "Demo".to_string(),
                current_version: "1.0.0".to_string(),
                latest_version: "1.1.0".to_string(),
                status: STATUS_AVAILABLE.to_string(),
                message: String::new(),
            }],
        };
        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(value["checkedAt"], "2026-11-28T12:00:00Z");
        assert_eq!(value["updatedCount"], 0);
        assert_eq!(value["items"][0]["pluginId"], "demo");
        assert_eq!(value["items"][0]["currentVersion"], "1.0.0");
        assert_eq!(value["items"][0]["latestVersion"], "1.1.0");
        assert_eq!(value["items"][0]["status"], "available");
    }

    #[tokio::test]
    async fn empty_full_checks_write_the_timestamp_without_network() {
        let db = test_db();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().to_path_buf());

        let summary = check_and_update_plugins(&manager, None, false, true)
            .await
            .unwrap();
        assert!(summary.items.is_empty());
        assert_eq!(summary.updated_count, 0);
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .last_auto_update_check_at
                .as_deref(),
            Some(summary.checked_at.as_str())
        );
    }

    #[tokio::test]
    async fn check_only_does_not_write_the_timestamp() {
        let db = test_db();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().to_path_buf());

        check_plugins_read_only(&manager, None).await.unwrap();
        assert!(store::get_plugin_settings(&db)
            .unwrap()
            .last_auto_update_check_at
            .is_none());

        let mut settings = PluginSettings::default();
        settings.auto_update_enabled = true;
        store::save_plugin_settings(&db, &settings).unwrap();
        check_plugins_read_only(&manager, None).await.unwrap();
        assert!(store::get_plugin_settings(&db)
            .unwrap()
            .last_auto_update_check_at
            .is_none());
    }

    #[tokio::test]
    async fn a_missing_plugin_id_is_an_error() {
        let db = test_db();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db, dir.path().to_path_buf());

        let error = check_and_update_plugins(&manager, Some("missing"), false, true)
            .await
            .unwrap_err();
        assert!(error.contains("not installed"));
    }

    fn test_client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn github_probe_reads_the_trimmed_package_version() {
        let server = test_http_server::start(vec![TestReply::Body(
            br#"{"name":"demo","version":" 1.2.3 "}"#.to_vec(),
        )])
        .await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", server.base_url);

        let version = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            None,
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(version, "1.2.3");
        assert_eq!(server.hits(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn github_probe_retries_transient_statuses() {
        let server = test_http_server::start(vec![
            TestReply::Status(503),
            TestReply::Status(429),
            TestReply::Body(br#"{"version":"2.0.0"}"#.to_vec()),
        ])
        .await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", server.base_url);

        let version = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            None,
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(version, "2.0.0");
        assert_eq!(server.hits(), 3);
        server.abort();
    }

    #[tokio::test]
    async fn github_probe_does_not_retry_not_found() {
        let server = test_http_server::start(vec![
            TestReply::Status(404),
            TestReply::Body(br#"{"version":"2.0.0"}"#.to_vec()),
        ])
        .await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", server.base_url);

        let error = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            None,
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap_err();

        assert!(error.contains("404"), "{error}");
        assert_eq!(server.hits(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn github_probe_rejects_invalid_json_and_missing_version() {
        let invalid_server = test_http_server::start(vec![TestReply::Body(b"not json".to_vec())])
            .await;
        let invalid_url = format!("{}/owner/repo/HEAD/package.json", invalid_server.base_url);
        let error = fetch_github_latest_version_from(
            &test_client(),
            &invalid_url,
            None,
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap_err();
        assert!(error.contains("invalid JSON"), "{error}");
        assert_eq!(invalid_server.hits(), 1);
        invalid_server.abort();

        let empty_server = test_http_server::start(vec![TestReply::Body(
            br#"{"name":"demo","version":"   "}"#.to_vec(),
        )])
        .await;
        let empty_url = format!("{}/owner/repo/HEAD/package.json", empty_server.base_url);
        let error = fetch_github_latest_version_from(
            &test_client(),
            &empty_url,
            None,
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap_err();
        assert!(error.contains("has no version"), "{error}");
        assert_eq!(empty_server.hits(), 1);
        empty_server.abort();
    }

    #[tokio::test]
    async fn github_probe_falls_back_to_mirror_after_direct_failures() {
        let direct_server = test_http_server::start(vec![
            TestReply::Status(503),
            TestReply::Status(503),
            TestReply::Status(503),
        ])
        .await;
        let mirror_server = test_http_server::start(vec![TestReply::Body(
            br#"{"version":"3.1.0"}"#.to_vec(),
        )])
        .await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", direct_server.base_url);

        let version = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            Some(&mirror_server.base_url),
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(version, "3.1.0");
        assert_eq!(direct_server.hits(), 3);
        assert_eq!(mirror_server.hits(), 1);
        direct_server.abort();
        mirror_server.abort();
    }

    #[tokio::test]
    async fn github_probe_falls_back_to_mirror_on_client_error() {
        let direct_server = test_http_server::start(vec![TestReply::Status(404)]).await;
        let mirror_server = test_http_server::start(vec![TestReply::Body(
            br#"{"version":"3.2.0"}"#.to_vec(),
        )])
        .await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", direct_server.base_url);

        let version = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            Some(&mirror_server.base_url),
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap();

        assert_eq!(version, "3.2.0");
        assert_eq!(direct_server.hits(), 1);
        assert_eq!(mirror_server.hits(), 1);
        direct_server.abort();
        mirror_server.abort();
    }

    #[tokio::test]
    async fn github_probe_mirror_failure_redacts_credentials() {
        let direct_server = test_http_server::start(vec![TestReply::Status(404)]).await;
        let mirror_server = test_http_server::start(vec![TestReply::Status(404)]).await;
        let direct_url = format!("{}/owner/repo/HEAD/package.json", direct_server.base_url);
        let mirror = format!("http://alice:hunter2@{}", mirror_server.address);

        let error = fetch_github_latest_version_from(
            &test_client(),
            &direct_url,
            Some(&mirror),
            &[std::time::Duration::ZERO, std::time::Duration::ZERO],
        )
        .await
        .unwrap_err();

        assert!(error.contains("mirror also failed"), "{error}");
        assert!(!error.contains("alice"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
        assert_eq!(direct_server.hits(), 1);
        assert_eq!(mirror_server.hits(), 1);
        direct_server.abort();
        mirror_server.abort();
    }

    fn write_git_plugin_package(fixture: &GitRepoFixture, html: &str) {
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"1.0.0","main":"index.js","magpie":{"page":{"file":"index.html"}}}"#,
        );
        fixture.write_file("packages/demo/index.js", "export default {};\n");
        fixture.write_file("packages/demo/index.html", html);
    }

    #[test]
    fn git_subdir_specs_are_pinned_only_for_commit_shas_and_auto_updated_when_unpinned() {
        assert!(!is_pinned_git_subdir_spec(
            "git://127.0.0.1:1/repo.git#:packages/demo"
        ));
        assert!(!is_pinned_git_subdir_spec(
            "git://127.0.0.1:1/repo.git#main:packages/demo"
        ));
        assert!(!is_pinned_git_subdir_spec(
            "git://127.0.0.1:1/repo.git#v1.0.0:packages/demo"
        ));
        assert!(!is_pinned_git_subdir_spec("github:owner/repo#main"));
        assert!(is_pinned_git_subdir_spec(
            "git://127.0.0.1:1/repo.git#abcdef1:packages/demo"
        ));
        assert!(is_pinned_git_subdir_spec(&format!(
            "github:owner/repo#{}:packages/demo",
            "0123456789ABCDEF".repeat(2) + "01234567"
        )));
        assert!(is_pinned_git_subdir_spec(
            "https://github.com/owner/repo#deadbeef:packages/demo"
        ));

        let mut records = vec![
            record(
                "git-branch",
                "git",
                "git://127.0.0.1:1/repo.git#main:packages/demo",
                "1.0.0",
            ),
            record(
                "git-default",
                "git",
                "git://127.0.0.1:1/repo.git#:packages/demo",
                "1.0.0",
            ),
            record(
                "git-pinned",
                "git",
                "git://127.0.0.1:1/repo.git#abcdef1:packages/demo",
                "1.0.0",
            ),
            record(
                "git-disabled",
                "git",
                "git://127.0.0.1:1/repo.git#main:packages/demo",
                "1.0.0",
            ),
        ];
        records[3].enabled = false;

        let ids: Vec<&str> = auto_update_candidates(&records)
            .into_iter()
            .map(|record| record.id.as_str())
            .collect();
        assert_eq!(ids, vec!["git-branch", "git-default"]);
    }

    #[tokio::test]
    async fn git_branch_plugins_check_apply_and_preserve_user_owned_fields() {
        let fixture = GitRepoFixture::new();
        write_git_plugin_package(&fixture, "<html>version A</html>");
        let commit_a = fixture.commit_and_push("commit A");
        let spec = fixture.spec(Some("main"), "packages/demo");

        let db = test_db();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().to_path_buf());
        let installed = installer::install_plugin(
            manager.db(),
            manager.paths(),
            manager.bun(),
            None,
            &spec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(installed.id, "git-demo");
        assert_eq!(installed.source_type, "git");

        let mut original = installed.clone();
        original.options = json!({ "mode": "custom" });
        original.enabled = false;
        original.installed_at = "2025-01-01T00:00:00Z".to_string();
        original.sort_order = Some(7);
        let original = store::upsert_installed_plugin(&db, &original).unwrap();
        let target = installer::plugin_target_path(manager.paths(), &original);
        assert_eq!(
            git_plugin::read_git_plugin_meta(&target)
                .unwrap()
                .commit_sha,
            commit_a
        );
        assert!(target.join("index.html").is_file());

        fixture.write_file("packages/demo/index.html", "<html>version B</html>");
        let commit_b = fixture.commit_and_push("commit B keeps version 1.0.0");
        assert_ne!(commit_a, commit_b);

        let summary = check_plugins_read_only(&manager, None).await.unwrap();
        assert_eq!(summary.available_count, 1, "{summary:?}");
        let item = &summary.items[0];
        assert_eq!(item.status, STATUS_AVAILABLE);
        assert_eq!(item.latest_version, commit_b[..7]);
        assert_eq!(item.current_version, "1.0.0");
        assert_eq!(
            git_plugin::read_git_plugin_meta(&target)
                .unwrap()
                .commit_sha,
            commit_a
        );
        assert_eq!(
            std::fs::read_to_string(target.join("index.html")).unwrap(),
            "<html>version A</html>"
        );

        let summary = check_and_update_plugins(&manager, None, true, true)
            .await
            .unwrap();
        assert_eq!(summary.updated_count, 1, "{summary:?}");
        assert_eq!(summary.items[0].status, STATUS_UPDATED);
        assert_eq!(summary.items[0].latest_version, "1.0.0");
        let updated = store::get_installed_plugin(&db, "git-demo")
            .unwrap()
            .unwrap();
        assert_eq!(updated.spec, original.spec);
        assert_eq!(updated.options, json!({ "mode": "custom" }));
        assert!(!updated.enabled);
        assert_eq!(updated.installed_at, "2025-01-01T00:00:00Z");
        assert_eq!(updated.sort_order, Some(7));
        assert_eq!(updated.market_id, original.market_id);
        assert_eq!(updated.version, "1.0.0");
        assert_eq!(
            git_plugin::read_git_plugin_meta(&target)
                .unwrap()
                .commit_sha,
            commit_b
        );
        assert_eq!(
            std::fs::read_to_string(target.join("index.html")).unwrap(),
            "<html>version B</html>"
        );

        let summary = check_plugins_read_only(&manager, Some("git-demo"))
            .await
            .unwrap();
        assert_eq!(summary.available_count, 0, "{summary:?}");
        assert_eq!(summary.items[0].status, STATUS_UP_TO_DATE);
        assert_eq!(summary.items[0].latest_version, "1.0.0");

        // An explicit single-plugin refresh reinstalls even when the commit
        // did not change, and still keeps the user-owned fields.
        let summary = check_and_update_plugins(&manager, Some("git-demo"), true, true)
            .await
            .unwrap();
        assert_eq!(summary.updated_count, 1, "{summary:?}");
        assert_eq!(summary.items[0].status, STATUS_UPDATED);
        assert_eq!(summary.items[0].message, "Reinstalled from source");
        let reinstalled = store::get_installed_plugin(&db, "git-demo")
            .unwrap()
            .unwrap();
        assert_eq!(reinstalled.options, json!({ "mode": "custom" }));
        assert!(!reinstalled.enabled);
        assert_eq!(reinstalled.installed_at, "2025-01-01T00:00:00Z");
        assert_eq!(reinstalled.sort_order, Some(7));
    }

    #[tokio::test]
    async fn pinned_git_commit_installs_and_is_skipped_by_updates() {
        let fixture = GitRepoFixture::new();
        write_git_plugin_package(&fixture, "<html>version A</html>");
        let commit_a = fixture.commit_and_push("commit A");
        fixture.write_file("packages/demo/index.html", "<html>version B</html>");
        let commit_b = fixture.commit_and_push("commit B");
        assert_ne!(commit_a, commit_b);

        let db = test_db();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().to_path_buf());
        let spec = fixture.spec(Some(&commit_a), "packages/demo");
        let installed = installer::install_plugin(
            manager.db(),
            manager.paths(),
            manager.bun(),
            None,
            &spec,
            None,
        )
        .await
        .unwrap();
        let target = installer::plugin_target_path(manager.paths(), &installed);
        assert_eq!(
            git_plugin::read_git_plugin_meta(&target)
                .unwrap()
                .commit_sha,
            commit_a
        );
        assert_eq!(
            std::fs::read_to_string(target.join("index.html")).unwrap(),
            "<html>version A</html>"
        );
        assert!(auto_update_candidates(&[installed.clone()]).is_empty());

        let summary = check_plugins_read_only(&manager, Some("git-demo"))
            .await
            .unwrap();
        assert_eq!(summary.items[0].status, STATUS_SKIPPED);
        assert_eq!(summary.items[0].message, SKIP_PINNED);
        assert!(summary.items[0].latest_version.is_empty());

        let summary = check_and_update_plugins(&manager, Some("git-demo"), true, true)
            .await
            .unwrap();
        assert_eq!(summary.items[0].status, STATUS_SKIPPED);
        assert_eq!(summary.items[0].message, SKIP_PINNED);
        assert_eq!(summary.updated_count, 0);
        assert_eq!(
            git_plugin::read_git_plugin_meta(&target)
                .unwrap()
                .commit_sha,
            commit_a
        );
    }
}
