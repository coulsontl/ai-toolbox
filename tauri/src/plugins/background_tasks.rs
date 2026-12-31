//! Background maintenance for plugin accounts.
//!
//! The shared auth-refresh scheduler calls [`run_plugin_background_pass`] on
//! startup and every 15 minutes. The pass is deliberately lazy: it only asks
//! the Bun host for anything when the auth file has an OAuth account about to
//! expire. Otherwise no Bun runtime is downloaded or started. Daily check-ins
//! are owned by the dedicated [`super::checkin::CheckinScheduler`], which
//! keeps its own 30-second cadence and randomized per-account slots.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Value};
use crate::host::{AppHandle, Emitter};

use crate::db::SqliteDbState;

use super::bun_host::auth::{self, PluginAccountSummary};
use super::channel_usage::cache as usage_cache;
use super::channel_usage::http::UsageHttpClient;
use super::channel_usage::types::ChannelQuotaRecord;
use super::channel_usage::{refresh_channel_usage_with_client, MAX_USAGE_REFRESH_CONCURRENCY};
use super::custom_channels::{self, CustomChannelRecord, SyncCustomChannelModelsInput};
use super::dist;
use super::gateway_bridge::{self, PluginProviderRow};
use super::market;
use super::store;
use super::types::{InstalledPluginRecord, MarketSourceRecord, PluginAccountMetaRecord};
use super::{updater, PluginManagerState};

/// Refresh an OAuth token once it is this close to expiry (or already past).
pub const REFRESH_LEAD_MS: i64 = 15 * 60 * 1000;
/// Bounds a plugin's declared `renewLead`, so a broken manifest can neither
/// renew every minute nor defer renewal for days.
pub const MIN_REFRESH_LEAD_MS: i64 = 60_000;
pub const MAX_REFRESH_LEAD_MS: i64 = 86_400_000;
/// How often a custom channel with `auto_sync_models` refreshes its models.
pub const CUSTOM_CHANNEL_AUTO_SYNC_INTERVAL_MINUTES: i64 = 60;
/// How long a market source that failed a background refresh is skipped, so an
/// offline install does not retry a dead URL on every pass.
pub const MARKET_REFRESH_FAILURE_BACKOFF_SECS: i64 = 30 * 60;

fn beijing_zone() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8 is a valid fixed offset")
}

fn beijing_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&beijing_zone())
}

/// One startup/interval pass: renew due OAuth tokens and run the periodic
/// maintenance tasks (plugin update check, custom-channel model sync, usage
/// refresh and stale market refresh). The account portion may be empty; the
/// update check is independent of plugin accounts. Daily check-ins are
/// scheduled separately by [`super::checkin::CheckinScheduler`].
pub async fn run_plugin_background_pass(manager: &PluginManagerState, app: Option<&AppHandle>) {
    let accounts = match auth::list_accounts(manager.db(), manager.paths()) {
        Ok(accounts) => accounts,
        Err(error) => {
            log::debug!("plugin background pass could not read plugin-auth.json: {error}");
            Vec::new()
        }
    };
    if !accounts.is_empty() {
        let records = store::list_installed_plugins(manager.db()).unwrap_or_default();
        let metas = store::list_account_metas(manager.db()).unwrap_or_default();
        let meta_by_account: HashMap<&str, &PluginAccountMetaRecord> =
            metas.iter().map(|meta| (meta.id.as_str(), meta)).collect();
        let now = beijing_now();
        // Renewal leads and dynamic provider ownership come from the last
        // provider listing when one is cached. Never ask the host for a
        // listing here: that would start Bun before any account is due.
        let provider_rows = manager.gateway().cached_provider_rows();
        let plugin_resolution = PluginResolutionContext::from_records(&records, &provider_rows);

        refresh_due_accounts(
            manager,
            &accounts,
            &meta_by_account,
            &plugin_resolution,
            &provider_rows,
            now,
        )
        .await;
    }

    maybe_auto_update_plugins(manager, app).await;
    maybe_auto_sync_custom_channel_models(manager, app).await;
    maybe_auto_refresh_custom_channel_usage(manager, app).await;
    maybe_refresh_stale_markets(manager, app).await;
}

/// Whether a custom channel's periodic model sync is due.
///
/// Disabled channels and channels without `auto_sync_models` are never due. A
/// missing, blank or unparseable `last_auto_sync_at` means "never synced" and
/// is due immediately.
pub(super) fn custom_channel_auto_sync_due(
    record: &CustomChannelRecord,
    now: DateTime<Utc>,
) -> bool {
    if !(record.enabled && record.auto_sync_models) {
        return false;
    }
    let Some(last_sync) = record
        .last_auto_sync_at
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    else {
        return true;
    };
    now.signed_duration_since(last_sync.with_timezone(&Utc))
        >= chrono::Duration::minutes(CUSTOM_CHANNEL_AUTO_SYNC_INTERVAL_MINUTES)
}

/// Run one due auto-update check. Disabled, not-due, or candidate-free passes
/// return before any HTTP request or Bun start.
async fn maybe_auto_update_plugins(manager: &PluginManagerState, app: Option<&AppHandle>) {
    let settings = match store::get_plugin_settings(manager.db()) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!("plugin auto-update could not read settings: {error}");
            return;
        }
    };
    if !settings.auto_update_enabled {
        return;
    }
    if !updater::auto_update_due(&settings, Utc::now()) {
        return;
    }
    let records = match store::list_installed_plugins(manager.db()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("plugin auto-update could not read installed plugins: {error}");
            return;
        }
    };
    if updater::auto_update_candidates(&records).is_empty() {
        return;
    }

    let Ok(_update_guard) = manager.update_lock.try_lock() else {
        return;
    };
    match updater::check_and_update_plugins_locked(manager, None, true, false, true).await {
        Ok(summary) => {
            if summary.updated_count == 0 {
                return;
            }
            let updated_ids: Vec<&str> = summary
                .items
                .iter()
                .filter(|item| item.status == "updated")
                .map(|item| item.plugin_id.as_str())
                .collect();
            if let Some(app) = app {
                let _ = app.emit(
                    "plugins-updated",
                    json!({
                        "updatedCount": summary.updated_count,
                        "updatedIds": updated_ids,
                    }),
                );
            } else {
                log::info!(
                    "plugin auto-update completed without an AppHandle: {} updated",
                    summary.updated_count
                );
            }
        }
        Err(error) => {
            log::warn!("plugin auto-update pass failed: {error}");
            manager.host().record_log("updater", "error", &error);
        }
    }
}

/// What a background renewal result means for the `signed-out` hook notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepSignedInAction {
    None,
    Notified,
    Cleared,
}

/// Whether a renewal error text says the account must sign in again (expired,
/// revoked or rejected token) rather than a transient failure.
fn sign_in_error_means_expired(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "expired",
        "revoked",
        "invalid_grant",
        "invalid_token",
        "unauthorized",
        "sign in again",
        "signed out",
        "not signed in",
        "login required",
        "re-authenticate",
        "reauthenticate",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Map one `keepSignedIn` reply onto the hook notice action.
fn keep_signed_in_action(result: &Result<Value, String>) -> KeepSignedInAction {
    match result {
        Ok(value) => {
            let renewed = value
                .get("renewed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if renewed {
                return KeepSignedInAction::Cleared;
            }
            let gone = value.get("gone").and_then(Value::as_bool).unwrap_or(false);
            let error = value.get("error").and_then(Value::as_str).unwrap_or("");
            if gone || sign_in_error_means_expired(error) {
                KeepSignedInAction::Notified
            } else {
                KeepSignedInAction::None
            }
        }
        Err(error) => {
            if sign_in_error_means_expired(error) {
                KeepSignedInAction::Notified
            } else {
                KeepSignedInAction::None
            }
        }
    }
}

/// Whether a failed background market refresh is still inside its backoff
/// window.
fn market_refresh_backoff_active(
    last_failure: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    last_failure.is_some_and(|failed_at| {
        now.signed_duration_since(failed_at)
            < chrono::Duration::seconds(MARKET_REFRESH_FAILURE_BACKOFF_SECS)
    })
}

/// Whether a market source should be refreshed by the background pass now:
/// enabled, cache stale (older than [`market::MARKET_CACHE_TTL_SECS`]), and
/// not inside the failure backoff window.
pub(super) fn market_refresh_due(
    source: &MarketSourceRecord,
    last_failure: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    source.enabled
        && market::is_market_cache_stale(source, now)
        && !market_refresh_backoff_active(last_failure, now)
}

/// Silently refresh enabled market sources whose cached registry is older than
/// [`market::MARKET_CACHE_TTL_SECS`].
///
/// With no due source this returns before building an HTTP client or touching
/// the network. A failed refresh keeps the previous cache and `last_synced_at`
/// untouched (only `last_error` is recorded) and backs that source off for
/// [`MARKET_REFRESH_FAILURE_BACKOFF_SECS`], so an offline machine does not
/// retry a dead URL every pass. Successful refreshes clear the backoff and
/// emit `plugin-markets-updated` once at the end.
async fn maybe_refresh_stale_markets(manager: &PluginManagerState, app: Option<&AppHandle>) {
    let sources = match store::list_market_sources(manager.db()) {
        Ok(sources) => sources,
        Err(error) => {
            log::warn!("market background refresh could not read market sources: {error}");
            return;
        }
    };
    let now = Utc::now();
    let due: Vec<MarketSourceRecord> = {
        let failures = manager
            .market_refresh_failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sources
            .into_iter()
            .filter(|source| {
                market_refresh_due(source, failures.get(&source.id).copied(), now)
            })
            .collect()
    };
    if due.is_empty() {
        return;
    }
    let client = match manager.http_client().await {
        Ok(client) => client,
        Err(error) => {
            log::warn!("market background refresh could not build an HTTP client: {error}");
            return;
        }
    };
    let mirror = dist::configured_github_mirror(manager.db());
    let mut refreshed_ids: Vec<String> = Vec::new();
    for mut source in due {
        let outcome = market::refresh_market_source_with_mirror(
            &client,
            manager.paths(),
            &source,
            mirror.as_deref(),
        )
        .await;
        if outcome.last_error.is_none() {
            source.plugin_count = outcome.listings.len();
            source.last_synced_at = Some(super::commands::now_rfc3339());
            source.last_error = None;
            match store::upsert_market_source(manager.db(), &source) {
                Ok(_) => {
                    let mut failures = manager
                        .market_refresh_failures
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    failures.remove(&source.id);
                    refreshed_ids.push(source.id);
                }
                Err(error) => {
                    log::warn!(
                        "market background refresh could not save '{}': {error}",
                        source.id
                    );
                }
            }
        } else {
            let error = outcome.last_error.unwrap_or_default();
            log::warn!(
                "market background refresh failed for '{}': {error}",
                source.id
            );
            // Keep the previous cache, plugin count and `last_synced_at`; a
            // failed refresh must not look like a fresh sync.
            source.last_error = Some(error);
            if let Err(save_error) = store::upsert_market_source(manager.db(), &source) {
                log::warn!(
                    "market background refresh could not record the error of '{}': {save_error}",
                    source.id
                );
            }
            let mut failures = manager
                .market_refresh_failures
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            failures.insert(source.id, Utc::now());
        }
    }
    if refreshed_ids.is_empty() {
        return;
    }
    if let Some(app) = app {
        let _ = app.emit(
            "plugin-markets-updated",
            json!({ "marketIds": refreshed_ids }),
        );
    } else {
        log::info!(
            "plugin background pass refreshed {} market source(s) without an AppHandle",
            refreshed_ids.len()
        );
    }
}

/// Run one due model-sync pass for custom channels.
///
/// Only channels that are enabled and opted into `auto_sync_models` are
/// considered; with no candidates this returns before any HTTP request. Each
/// channel is synced independently, so one failure never stops the others.
/// `config-changed` is only emitted when at least one channel gained models.
async fn maybe_auto_sync_custom_channel_models(
    manager: &PluginManagerState,
    app: Option<&AppHandle>,
) {
    let records = match custom_channels::list_custom_channel_records(manager.db()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("custom channel auto-sync could not read channels: {error}");
            return;
        }
    };
    let now = Utc::now();
    let due: Vec<&CustomChannelRecord> = records
        .iter()
        .filter(|record| custom_channel_auto_sync_due(record, now))
        .collect();
    if due.is_empty() {
        return;
    }
    let http_client = match manager.http_client().await {
        Ok(client) => client,
        Err(error) => {
            log::warn!("custom channel auto-sync could not build an HTTP client: {error}");
            return;
        }
    };
    let mut added_total = 0usize;
    for record in due {
        let input = SyncCustomChannelModelsInput {
            id: Some(record.id.clone()),
            persist: true,
            ..SyncCustomChannelModelsInput::default()
        };
        match custom_channels::sync_custom_channel_models(manager.db(), &http_client, input).await {
            Ok(result) => added_total += result.added_count,
            Err(error) => {
                log::warn!(
                    "custom channel auto-sync failed for '{}': {error}",
                    record.id
                );
            }
        }
    }
    if added_total > 0 {
        if let Some(app) = app {
            let _ = app.emit("config-changed", "custom-channels");
        }
    }
}

/// Whether a custom channel's periodic usage/balance refresh is due.
///
/// Disabled channels, channels without an enabled usage config, and channels
/// with `auto_refresh_minutes == 0` are never due. A missing cache record or
/// unparseable timestamp means "never queried" and is due immediately;
/// otherwise the most recent `last_attempt_at` (falling back to the cache
/// record's `updated_at`) decides.
pub(super) fn custom_channel_usage_refresh_due(
    record: &CustomChannelRecord,
    cached: Option<&ChannelQuotaRecord>,
    now: DateTime<Utc>,
) -> bool {
    if !record.enabled {
        return false;
    }
    let Some(config) = record.usage_query.as_ref() else {
        return false;
    };
    if !config.enabled || config.auto_refresh_minutes == 0 {
        return false;
    }
    let Some(cached) = cached else {
        return true;
    };
    let last_attempt = cached
        .entries
        .iter()
        .filter_map(|entry| DateTime::parse_from_rfc3339(entry.last_attempt_at.trim()).ok())
        .map(|value| value.with_timezone(&Utc))
        .max()
        .or_else(|| {
            DateTime::parse_from_rfc3339(cached.updated_at.trim())
                .ok()
                .map(|value| value.with_timezone(&Utc))
        });
    let Some(last_attempt) = last_attempt else {
        return true;
    };
    now.signed_duration_since(last_attempt)
        >= chrono::Duration::minutes(i64::from(config.auto_refresh_minutes))
}

/// Run one due usage/balance refresh pass for custom channels.
///
/// Reads only SQLite and the local quota cache first; with no due candidates
/// this returns before creating an HTTP client or touching the network.
async fn maybe_auto_refresh_custom_channel_usage(
    manager: &PluginManagerState,
    app: Option<&AppHandle>,
) {
    let records = match custom_channels::list_custom_channel_records(manager.db()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("custom channel usage refresh could not read channels: {error}");
            return;
        }
    };
    let cached_records = match usage_cache::list_channel_quotas(manager.paths()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("custom channel usage refresh could not read quota cache: {error}");
            Vec::new()
        }
    };
    let cached_by_channel: HashMap<&str, &ChannelQuotaRecord> = cached_records
        .iter()
        .map(|record| (record.channel_id.as_str(), record))
        .collect();
    let now = Utc::now();
    let due: Vec<CustomChannelRecord> = records
        .iter()
        .filter(|record| {
            custom_channel_usage_refresh_due(
                record,
                cached_by_channel.get(record.id.as_str()).copied(),
                now,
            )
        })
        .cloned()
        .collect();
    if due.is_empty() {
        return;
    }
    let mut updated_count = 0usize;
    for chunk in due.chunks(MAX_USAGE_REFRESH_CONCURRENCY) {
        let futures = chunk.iter().map(|record| async move {
            let client = UsageHttpClient::from_db_with_selection(
                manager.db(),
                record.proxy.as_ref(),
            )
            .await?;
            refresh_channel_usage_with_client(
                manager.db(),
                manager.paths(),
                &client,
                record,
                None,
            )
            .await
        });
        for (record, result) in chunk.iter().zip(futures_util::future::join_all(futures).await) {
            match result {
                Ok(_) => updated_count += 1,
                Err(error) => {
                    log::warn!(
                        "custom channel usage refresh failed for '{}': {error}",
                        record.id
                    );
                }
            }
        }
    }
    if updated_count > 0 {
        if let Some(app) = app {
            let _ = app.emit("config-changed", "custom-channel-quotas");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn refresh_due_accounts(
    manager: &PluginManagerState,
    accounts: &[PluginAccountSummary],
    meta_by_account: &HashMap<&str, &PluginAccountMetaRecord>,
    plugin_resolution: &PluginResolutionContext,
    provider_rows: &[PluginProviderRow],
    now: DateTime<FixedOffset>,
) {
    let now_ms = now.timestamp_millis();
    for account in accounts {
        let lead_ms = renew_lead_ms_for(&account.provider, provider_rows);
        if !refresh_due(account, now_ms, lead_ms) {
            continue;
        }
        let meta = meta_by_account.get(account.account.as_str()).copied();
        if !account_plugin_enabled(meta, &account.provider, plugin_resolution) {
            continue;
        }
        let proxy = match gateway_bridge::resolve_plugin_proxy(
            manager,
            &account.provider,
            &account.account,
            None,
        )
        .await
        {
            Ok(proxy) => proxy,
            Err(error) => {
                log::warn!(
                    "plugin background pass could not resolve the proxy of {}: {error}",
                    account.account
                );
                continue;
            }
        };
        let params = json!({
            "provider": account.provider,
            "account": account.account,
            "proxy": proxy,
        });
        // The host honours `auth.keepAlive !== false` and does nothing when the
        // token is not actually due for the plugin's own lead window.
        let renewal = manager.host().keep_signed_in(params).await;
        match keep_signed_in_action(&renewal) {
            KeepSignedInAction::Cleared => gateway_bridge::clear_sign_in_notified_for_account(
                manager,
                &account.provider,
                &account.account,
            ),
            KeepSignedInAction::Notified => gateway_bridge::notify_sign_in_expired_for_account(
                manager,
                &account.provider,
                &account.account,
            ),
            KeepSignedInAction::None => {}
        }
        match renewal {
            Ok(value) => log::debug!(
                "plugin background pass renewed {}: {}",
                account.account,
                value
                    .get("renewed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            ),
            Err(error) => log::debug!(
                "plugin background pass could not renew {}: {error}",
                account.account
            ),
        }
    }
}

/// What account-plugin resolution needs to know about the installed plugins.
///
/// Built once per background pass or check-in snapshot so every account is
/// judged against the same installed/enabled sets and provider ownership map.
#[derive(Clone, Debug, Default)]
pub struct PluginResolutionContext {
    /// Every installed plugin id, enabled or not.
    pub installed_plugin_ids: HashSet<String>,
    /// Every enabled plugin id.
    pub enabled_plugins: HashSet<String>,
    /// Provider id -> owning plugin id, from static `providers` declarations
    /// augmented by the cached runtime provider listing.
    pub provider_plugins: HashMap<String, String>,
    /// Whether at least one enabled dynamic provider plugin has a provider
    /// entry but no static `providers` list (see
    /// [`is_dynamic_provider_plugin`]). Its provider ids only exist at
    /// runtime, so accounts whose provider has no known owner are allowed
    /// while one is enabled and no provider listing has been cached yet.
    pub has_enabled_dynamic_provider_plugin: bool,
    /// Whether at least one disabled dynamic provider plugin exists. Its
    /// runtime provider ids cannot be enumerated while it is off, so no
    /// provider can be declared uninstalled in that state.
    pub has_disabled_dynamic_provider_plugin: bool,
    /// Whether a non-empty cached provider listing was supplied. A cached
    /// listing covers every enabled plugin's providers, so a provider absent
    /// from it has no enabled owner.
    pub has_cached_provider_listing: bool,
}

impl PluginResolutionContext {
    /// Build the resolution context from installed plugin records plus the
    /// already-cached provider listing. Passing an empty listing is fine; this
    /// never probes the Bun host.
    pub fn from_records(
        records: &[InstalledPluginRecord],
        provider_rows: &[PluginProviderRow],
    ) -> Self {
        let installed_plugin_ids = records
            .iter()
            .map(|record| record.id.clone())
            .collect();
        let enabled_plugins = records
            .iter()
            .filter(|record| record.enabled)
            .map(|record| record.id.clone())
            .collect();
        let has_enabled_dynamic_provider_plugin = records
            .iter()
            .any(|record| record.enabled && is_dynamic_provider_plugin(record));
        let has_disabled_dynamic_provider_plugin = records
            .iter()
            .any(|record| !record.enabled && is_dynamic_provider_plugin(record));
        let has_cached_provider_listing = !provider_rows.is_empty();
        let mut provider_plugins = provider_plugin_ids(records);
        for row in provider_rows {
            let provider_id = row.id.trim();
            if provider_id.is_empty() || provider_plugins.contains_key(provider_id) {
                continue;
            }
            if let Some(record) = records
                .iter()
                .find(|record| provider_row_belongs_to_record(row, record))
            {
                provider_plugins.insert(provider_id.to_string(), record.id.clone());
            }
        }
        Self {
            installed_plugin_ids,
            enabled_plugins,
            provider_plugins,
            has_enabled_dynamic_provider_plugin,
            has_disabled_dynamic_provider_plugin,
            has_cached_provider_listing,
        }
    }

    /// Whether `provider_id` is provably not provided by any installed plugin.
    ///
    /// Known owners (static declarations, cached rows or account metadata
    /// naming an installed plugin) always rule uninstall out. A disabled
    /// dynamic plugin keeps its runtime providers unknown; an enabled dynamic
    /// plugin only covers them once a cached provider listing proves this id
    /// is absent.
    pub(crate) fn is_provably_uninstalled_provider(
        &self,
        provider_id: &str,
        metas: &HashMap<String, PluginAccountMetaRecord>,
    ) -> bool {
        let provider_id = provider_id.trim();
        if provider_id.is_empty() {
            return false;
        }
        if self.provider_plugins.contains_key(provider_id) {
            return false;
        }
        let owned_by_installed_meta = metas.values().any(|meta| {
            store::provider_id_for_meta(meta) == provider_id
                && self.installed_plugin_ids.contains(meta.plugin_id.trim())
        });
        if owned_by_installed_meta {
            return false;
        }
        if self.has_disabled_dynamic_provider_plugin {
            return false;
        }
        if self.has_enabled_dynamic_provider_plugin && !self.has_cached_provider_listing {
            return false;
        }
        true
    }
}

/// Whether an installed record is a dynamic provider plugin: it declares a
/// provider entry without a static `providers` list, so its provider ids only
/// exist at runtime (for example an OpenCode auth plugin).
///
/// Built-in plugins (`source_type == "builtin"`, currently only the pure
/// search plugin `builtin:search-x`) never provide dynamic providers.
pub(crate) fn is_dynamic_provider_plugin(record: &InstalledPluginRecord) -> bool {
    record.has_provider_entry
        && record.providers.is_empty()
        && record.source_type != "builtin"
}

/// Whether a cached provider row originated from an installed plugin record,
/// matched by its runtime `spec` against the record's spec, package name or
/// id.
pub(crate) fn provider_row_belongs_to_record(
    row: &PluginProviderRow,
    record: &InstalledPluginRecord,
) -> bool {
    let spec = row.spec.trim();
    if spec.is_empty() {
        return false;
    }
    record.spec.trim() == spec
        || record.package_name.trim() == spec
        || record.id.trim() == spec
}

/// Whether an account's plugin is installed and enabled.
///
/// A meta row that explicitly names an installed plugin is authoritative even
/// when that plugin is disabled. Legacy rows that stored the provider id as
/// `plugin_id` (for example `"anyrouter"`) are ignored because that value is
/// not an installed plugin id, falling back to provider ownership. Accounts
/// whose provider cannot be tied to a specific plugin are allowed only while
/// some enabled dynamic provider plugin exists and no provider listing is
/// cached; a cached listing is authoritative and rules them out.
pub(super) fn account_plugin_enabled(
    meta: Option<&PluginAccountMetaRecord>,
    provider: &str,
    plugin_resolution: &PluginResolutionContext,
) -> bool {
    if meta.is_some_and(|meta| !meta.enabled) {
        return false;
    }
    let plugin_id = meta
        .map(|meta| meta.plugin_id.trim())
        .filter(|plugin_id| !plugin_id.is_empty())
        .filter(|plugin_id| plugin_resolution.installed_plugin_ids.contains(*plugin_id))
        .map(str::to_string)
        .or_else(|| plugin_resolution.provider_plugins.get(provider).cloned());
    match plugin_id {
        Some(plugin_id) => plugin_resolution.enabled_plugins.contains(&plugin_id),
        None => {
            if plugin_resolution.has_cached_provider_listing {
                false
            } else {
                plugin_resolution.has_enabled_dynamic_provider_plugin
            }
        }
    }
}

/// Map every provider one installed plugin exposes to that plugin's id. The
/// first plugin wins, matching `providers` declarations' display order.
pub(super) fn provider_plugin_ids(records: &[InstalledPluginRecord]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for record in records {
        for provider in &record.providers {
            map.entry(provider.clone())
                .or_insert_with(|| record.id.clone());
        }
    }
    map
}

/// An enabled OAuth account with an expiry that is due for renewal.
fn refresh_due(account: &PluginAccountSummary, now_ms: i64, lead_ms: i64) -> bool {
    account.enabled
        && account.auth_type == "oauth"
        && account.has_refresh
        && account
            .expires_at
            .filter(|expires| *expires > 0)
            .is_some_and(|expires| expires - now_ms <= lead_ms)
}

/// The renewal lead a provider declared in the last cached listing, clamped
/// to a sane range. No cached row (or a plugin that does not renew through
/// the host) keeps the historical 15-minute lead.
fn renew_lead_ms_for(provider: &str, rows: &[PluginProviderRow]) -> i64 {
    rows.iter()
        .find(|row| row.id == provider)
        .filter(|row| row.renews)
        .and_then(|row| row.renew_lead_ms)
        .map(|lead| lead.clamp(MIN_REFRESH_LEAD_MS, MAX_REFRESH_LEAD_MS))
        .unwrap_or(REFRESH_LEAD_MS)
}

/// Persist one manual check-in result onto the account's metadata. The record
/// is created when the account never had one (a plugin signed in from the
/// host without the UI touching its row yet).
///
/// Kept as the metadata-only entry point used by callers that do not own run
/// logging; manual command runs go through
/// [`super::checkin::store::record_checkin_outcome`], which calls the same
/// underlying recorder and also appends a `manual` run record.
pub fn record_checkin_result(
    db: &SqliteDbState,
    provider: &str,
    account: Option<&str>,
    result: &Value,
) -> Result<PluginAccountMetaRecord, String> {
    super::checkin::store::record_meta_checkin_result(
        db,
        provider,
        account,
        "manual",
        None,
        result,
        beijing_now(),
    )
}

pub(super) fn find_account_meta(
    db: &SqliteDbState,
    account_key: &str,
    provider: &str,
) -> Result<PluginAccountMetaRecord, String> {
    let metas = store::list_account_metas(db)?;
    if let Some(record) = metas.iter().find(|meta| meta.id == account_key) {
        return Ok(record.clone());
    }
    let plugin_id =
        resolve_plugin_for_provider(db, provider).unwrap_or_else(|| provider.to_string());
    Ok(PluginAccountMetaRecord {
        id: account_key.to_string(),
        plugin_id,
        provider_id: provider.to_string(),
        ..PluginAccountMetaRecord::default()
    })
}

fn resolve_plugin_for_provider(db: &SqliteDbState, provider: &str) -> Option<String> {
    store::list_installed_plugins(db)
        .ok()?
        .into_iter()
        .find(|record| record.providers.iter().any(|value| value == provider))
        .map(|record| record.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::types::PluginKind;
    use crate::plugins::PluginManager;

    fn meta() -> PluginAccountMetaRecord {
        PluginAccountMetaRecord {
            id: "demo".to_string(),
            plugin_id: "demo-plugin".to_string(),
            provider_id: "demo".to_string(),
            enabled: true,
            auto_checkin: true,
            ..PluginAccountMetaRecord::default()
        }
    }

    #[test]
    fn only_near_expiry_oauth_accounts_are_renewed() {
        let now_ms = 1_800_000_000_000i64;
        let account = PluginAccountSummary {
            account: "demo".to_string(),
            provider: "demo".to_string(),
            auth_type: "oauth".to_string(),
            has_access: true,
            has_refresh: true,
            expires_at: Some(now_ms + 5 * 60 * 1000),
            enabled: true,
            ..PluginAccountSummary::default()
        };
        assert!(refresh_due(&account, now_ms, REFRESH_LEAD_MS));

        let mut later = account.clone();
        later.expires_at = Some(now_ms + 60 * 60 * 1000);
        assert!(!refresh_due(&later, now_ms, REFRESH_LEAD_MS));

        let mut expired = account.clone();
        expired.expires_at = Some(now_ms - 60 * 60 * 1000);
        assert!(refresh_due(&expired, now_ms, REFRESH_LEAD_MS));

        let mut no_refresh = account.clone();
        no_refresh.has_refresh = false;
        assert!(!refresh_due(&no_refresh, now_ms, REFRESH_LEAD_MS));

        let mut disabled = account.clone();
        disabled.enabled = false;
        assert!(!refresh_due(&disabled, now_ms, REFRESH_LEAD_MS));

        let mut api_key = account;
        api_key.auth_type = "api".to_string();
        assert!(!refresh_due(&api_key, now_ms, REFRESH_LEAD_MS));
    }

    #[test]
    fn a_declared_renew_lead_moves_the_renewal_window() {
        let now_ms = 1_800_000_000_000i64;
        let mut account = PluginAccountSummary {
            account: "demo".to_string(),
            provider: "demo".to_string(),
            auth_type: "oauth".to_string(),
            has_access: true,
            has_refresh: true,
            expires_at: Some(now_ms + 20 * 60 * 1000),
            enabled: true,
            ..PluginAccountSummary::default()
        };

        // 20 minutes out: not due under the default 15-minute lead.
        assert!(!refresh_due(
            &account,
            now_ms,
            renew_lead_ms_for("demo", &[])
        ));

        // A plugin that asks for a 30-minute lead is due now.
        let rows = vec![PluginProviderRow {
            id: "demo".to_string(),
            renews: true,
            renew_lead_ms: Some(30 * 60 * 1000),
            ..PluginProviderRow::default()
        }];
        assert_eq!(renew_lead_ms_for("demo", &rows), 30 * 60 * 1000);
        assert!(refresh_due(
            &account,
            now_ms,
            renew_lead_ms_for("demo", &rows)
        ));

        // The window is clamped, and a provider without a cached row keeps
        // the historical default.
        let clamped = vec![PluginProviderRow {
            id: "demo".to_string(),
            renews: true,
            renew_lead_ms: Some(25 * 60 * 60 * 1000),
            ..PluginProviderRow::default()
        }];
        assert_eq!(renew_lead_ms_for("demo", &clamped), MAX_REFRESH_LEAD_MS);
        assert_eq!(renew_lead_ms_for("other", &rows), REFRESH_LEAD_MS);
        assert_eq!(
            renew_lead_ms_for(
                "demo",
                &[PluginProviderRow {
                    id: "demo".to_string(),
                    renews: false,
                    renew_lead_ms: Some(30 * 60 * 1000),
                    ..PluginProviderRow::default()
                }]
            ),
            REFRESH_LEAD_MS
        );

        account.expires_at = Some(now_ms + 60 * 60 * 1000);
        assert!(!refresh_due(&account, now_ms, 30 * 60 * 1000));
    }

    #[test]
    fn background_renewal_outcomes_map_to_sign_in_notices() {
        assert_eq!(
            keep_signed_in_action(&Ok(json!({ "due": false, "renewed": false }))),
            KeepSignedInAction::None
        );
        assert_eq!(
            keep_signed_in_action(&Ok(json!({ "due": true, "renewed": true }))),
            KeepSignedInAction::Cleared
        );
        assert_eq!(
            keep_signed_in_action(&Ok(json!({
                "due": true,
                "renewed": false,
                "gone": true,
                "error": "the vendor refused the refresh"
            }))),
            KeepSignedInAction::Notified
        );
        assert_eq!(
            keep_signed_in_action(&Ok(json!({
                "due": true,
                "renewed": false,
                "gone": false,
                "error": "refresh token revoked"
            }))),
            KeepSignedInAction::Notified
        );
        assert_eq!(
            keep_signed_in_action(&Ok(json!({
                "due": true,
                "renewed": false,
                "gone": false,
                "error": "request timed out"
            }))),
            KeepSignedInAction::None
        );
        assert_eq!(
            keep_signed_in_action(&Err("invalid_grant: token expired".to_string())),
            KeepSignedInAction::Notified
        );
        assert_eq!(
            keep_signed_in_action(&Err("connection refused".to_string())),
            KeepSignedInAction::None
        );
        assert_eq!(
            keep_signed_in_action(&Err("not signed in".to_string())),
            KeepSignedInAction::Notified
        );
        assert!(sign_in_error_means_expired(
            "Token has EXPIRED, sign in again"
        ));
        assert!(!sign_in_error_means_expired("dns lookup failed"));
    }

    #[test]
    fn background_renewal_notice_is_deduplicated_and_cleared_on_success() {
        use crate::plugins::gateway_bridge;
        use crate::plugins::types::{InstalledPluginRecord, PluginContributions};

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "hooks-plugin".to_string(),
                spec: "hooks-plugin".to_string(),
                enabled: true,
                contributions: PluginContributions {
                    has_hooks: true,
                    hooks_entry: "index.hooks.js".to_string(),
                    ..Default::default()
                },
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        let manager = PluginManager::new(db, root.path().to_path_buf());

        // A failed pass whose vendor rejected the sign-in asks for a notice.
        let action = keep_signed_in_action(&Ok(json!({
            "due": true,
            "renewed": false,
            "gone": true,
            "error": "expired"
        })));
        assert_eq!(action, KeepSignedInAction::Notified);
        let first = gateway_bridge::take_sign_in_expired_notice(&manager, "demo", "demo#2")
            .expect("first notice");
        assert_eq!(first["provider"], "demo");
        assert_eq!(first["account"], "demo#2");
        assert_eq!(first["state"], "signed-out");
        // A second failed pass for the same account is deduplicated.
        assert!(gateway_bridge::take_sign_in_expired_notice(&manager, "demo", "demo#2").is_none());

        // A successful renewal clears the marker so a later expiry notifies again.
        let action = keep_signed_in_action(&Ok(json!({ "due": true, "renewed": true })));
        assert_eq!(action, KeepSignedInAction::Cleared);
        gateway_bridge::clear_sign_in_notified_for_account(&manager, "demo", "demo#2");
        assert!(gateway_bridge::take_sign_in_expired_notice(&manager, "demo", "demo#2").is_some());
    }

    #[test]
    fn provider_mapping_uses_the_first_plugin_that_declares_it() {
        let records = vec![
            InstalledPluginRecord {
                id: "first".to_string(),
                providers: vec!["demo".to_string()],
                ..InstalledPluginRecord::default()
            },
            InstalledPluginRecord {
                id: "second".to_string(),
                package_name: "second-package".to_string(),
                providers: vec!["demo".to_string(), "other".to_string()],
                ..InstalledPluginRecord::default()
            },
        ];
        let map = provider_plugin_ids(&records);
        assert_eq!(map.get("demo").map(String::as_str), Some("first"));
        assert_eq!(map.get("other").map(String::as_str), Some("second"));

        // Cached runtime rows only fill providers with no static declaration,
        // matching the row spec against spec, package name or plugin id.
        let rows = vec![
            PluginProviderRow {
                id: "demo".to_string(),
                spec: "second-package".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "runtime-by-spec".to_string(),
                spec: "second-package".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "runtime-by-id".to_string(),
                spec: "first".to_string(),
                ..PluginProviderRow::default()
            },
        ];
        let context = PluginResolutionContext::from_records(&records, &rows);
        assert_eq!(
            context.provider_plugins.get("demo").map(String::as_str),
            Some("first"),
            "a static declaration must win over a cached row"
        );
        assert_eq!(
            context
                .provider_plugins
                .get("runtime-by-spec")
                .map(String::as_str),
            Some("second")
        );
        assert_eq!(
            context
                .provider_plugins
                .get("runtime-by-id")
                .map(String::as_str),
            Some("first")
        );
    }

    #[test]
    fn manual_checkin_results_are_persisted() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                package_name: "demo-plugin".to_string(),
                kind: PluginKind::Provider,
                enabled: true,
                providers: vec!["demo".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let saved = record_checkin_result(
            &db,
            "demo",
            None,
            &json!({
                "outcome": "claimed",
                "credit": 12.5,
                "streak": 3,
                "message": "checked in",
                "until": "2026-11-27T02:00:00Z"
            }),
        )
        .unwrap();
        assert_eq!(saved.id, "demo");
        assert_eq!(saved.plugin_id, "demo-plugin");
        assert_eq!(saved.last_checkin_outcome.as_deref(), Some("claimed"));
        assert_eq!(saved.last_checkin_credit, Some(12.5));
        assert_eq!(saved.last_checkin_streak, Some(3));
        assert_eq!(saved.last_checkin_message.as_deref(), Some("checked in"));
        assert!(saved.last_checkin_day.is_some());
        assert!(saved.last_checkin_at.is_some());
        assert_eq!(
            saved.last_checkin_until.as_deref(),
            Some("2026-11-27T02:00:00Z")
        );
        assert!(!saved.auto_checkin);

        // A second result updates the same row instead of adding one.
        record_checkin_result(
            &db,
            "demo",
            Some("demo"),
            &json!({"outcome": "failed", "message": "offline"}),
        )
        .unwrap();
        let listed = store::list_account_metas(&db).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].last_checkin_outcome.as_deref(), Some("failed"));
    }

    fn provider_plugin_record(id: &str, providers: &[&str], enabled: bool) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            package_name: id.to_string(),
            kind: PluginKind::Provider,
            enabled,
            has_provider_entry: true,
            providers: providers.iter().map(|provider| provider.to_string()).collect(),
            ..InstalledPluginRecord::default()
        }
    }

    fn dynamic_open_code_plugin(enabled: bool) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: "opencode-anyrouter-auth".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            package_name: "opencode-anyrouter-auth".to_string(),
            kind: PluginKind::Provider,
            enabled,
            has_provider_entry: true,
            providers: Vec::new(),
            ..InstalledPluginRecord::default()
        }
    }

    fn legacy_anyrouter_meta() -> PluginAccountMetaRecord {
        PluginAccountMetaRecord {
            id: "anyrouter".to_string(),
            plugin_id: "anyrouter".to_string(),
            provider_id: "anyrouter".to_string(),
            enabled: true,
            ..PluginAccountMetaRecord::default()
        }
    }

    #[test]
    fn accounts_need_an_enabled_plugin() {
        let records = vec![provider_plugin_record("demo-plugin", &["demo"], true)];
        let context = PluginResolutionContext::from_records(&records, &[]);
        let mut record = meta();
        assert!(account_plugin_enabled(Some(&record), "demo", &context));

        record.enabled = false;
        assert!(!account_plugin_enabled(Some(&record), "demo", &context));

        let disabled_records = vec![provider_plugin_record("demo-plugin", &["demo"], false)];
        let disabled_context = PluginResolutionContext::from_records(&disabled_records, &[]);
        assert!(!account_plugin_enabled(
            Some(&meta()),
            "demo",
            &disabled_context
        ));
        assert!(!account_plugin_enabled(None, "unknown", &context));
    }

    #[test]
    fn dynamic_provider_plugin_allows_accounts_with_a_legacy_provider_plugin_id() {
        let records = vec![dynamic_open_code_plugin(true)];
        let context = PluginResolutionContext::from_records(&records, &[]);
        assert!(context.has_enabled_dynamic_provider_plugin);
        assert!(!context.provider_plugins.contains_key("anyrouter"));
        assert!(account_plugin_enabled(
            Some(&legacy_anyrouter_meta()),
            "anyrouter",
            &context
        ));

        // A cached runtime row maps the dynamic provider id back to its
        // plugin; the explicit owner still resolves as enabled.
        let rows = vec![PluginProviderRow {
            id: "anyrouter".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            ..PluginProviderRow::default()
        }];
        let cached_context = PluginResolutionContext::from_records(&records, &rows);
        assert_eq!(
            cached_context
                .provider_plugins
                .get("anyrouter")
                .map(String::as_str),
            Some("opencode-anyrouter-auth")
        );
        assert!(account_plugin_enabled(
            Some(&legacy_anyrouter_meta()),
            "anyrouter",
            &cached_context
        ));
    }

    #[test]
    fn disabled_dynamic_provider_plugin_blocks_its_accounts() {
        let records = vec![dynamic_open_code_plugin(false)];
        let context = PluginResolutionContext::from_records(&records, &[]);
        assert!(!context.has_enabled_dynamic_provider_plugin);
        assert!(!account_plugin_enabled(
            Some(&legacy_anyrouter_meta()),
            "anyrouter",
            &context
        ));

        let rows = vec![PluginProviderRow {
            id: "anyrouter".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            ..PluginProviderRow::default()
        }];
        let cached_context = PluginResolutionContext::from_records(&records, &rows);
        assert!(!account_plugin_enabled(
            Some(&legacy_anyrouter_meta()),
            "anyrouter",
            &cached_context
        ));
    }

    #[test]
    fn disabled_static_provider_plugin_is_not_rescued_by_an_enabled_dynamic_plugin() {
        let records = vec![
            provider_plugin_record("qoder-plugin", &["qoder"], false),
            dynamic_open_code_plugin(true),
        ];
        let context = PluginResolutionContext::from_records(&records, &[]);
        assert!(context.has_enabled_dynamic_provider_plugin);
        assert_eq!(
            context.provider_plugins.get("qoder").map(String::as_str),
            Some("qoder-plugin")
        );

        let mut qoder_meta = meta();
        qoder_meta.id = "qoder".to_string();
        qoder_meta.plugin_id = "qoder-plugin".to_string();
        qoder_meta.provider_id = "qoder".to_string();
        assert!(!account_plugin_enabled(Some(&qoder_meta), "qoder", &context));

        // Even a legacy meta row storing the provider id as `plugin_id` must
        // still resolve to the disabled static plugin.
        qoder_meta.plugin_id = "qoder".to_string();
        assert!(!account_plugin_enabled(Some(&qoder_meta), "qoder", &context));

        // The enabled dynamic plugin's own accounts still work.
        assert!(account_plugin_enabled(
            Some(&legacy_anyrouter_meta()),
            "anyrouter",
            &context
        ));
    }

    fn auto_sync_channel() -> CustomChannelRecord {
        CustomChannelRecord {
            id: "custom-auto-sync".to_string(),
            name: "Auto Sync".to_string(),
            protocol: "openai-chat".to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "sk-test-1234567890".to_string(),
            api_keys: vec![],
            key_strategy: "round_robin".to_string(),
            disabled_api_keys: vec![],
            header_overrides: vec![],
            body_overrides: vec![],
            transform_options: Default::default(),
            endpoints: vec![],
            model_protocols: vec![],
            tags: vec![],
            models: vec![],
            auto_sync_models: true,
            auto_sync_model_pattern: String::new(),
            last_auto_sync_at: None,
            enabled: true,
            remark: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            usage_query: None,
            proxy: None,
            rate_limit: None,
        }
    }

    #[test]
    fn custom_channel_auto_sync_due_respects_enablement_and_the_interval() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut record = auto_sync_channel();

        assert!(
            custom_channel_auto_sync_due(&record, now),
            "a channel that never synced is due"
        );

        record.last_auto_sync_at = Some("   ".to_string());
        assert!(
            custom_channel_auto_sync_due(&record, now),
            "a blank timestamp is treated as never synced"
        );

        record.last_auto_sync_at = Some("not-a-timestamp".to_string());
        assert!(
            custom_channel_auto_sync_due(&record, now),
            "an unparseable timestamp is treated as never synced"
        );

        record.last_auto_sync_at = Some((now - chrono::Duration::minutes(59)).to_rfc3339());
        assert!(!custom_channel_auto_sync_due(&record, now));

        record.last_auto_sync_at = Some((now - chrono::Duration::minutes(60)).to_rfc3339());
        assert!(custom_channel_auto_sync_due(&record, now));

        record.last_auto_sync_at = Some((now - chrono::Duration::minutes(5)).to_rfc3339());
        record.auto_sync_models = false;
        assert!(!custom_channel_auto_sync_due(&record, now));

        record.auto_sync_models = true;
        record.enabled = false;
        assert!(!custom_channel_auto_sync_due(&record, now));
    }

    fn usage_refresh_channel(
        config_enabled: bool,
        auto_refresh_minutes: u32,
    ) -> CustomChannelRecord {
        use crate::plugins::channel_usage::types::CustomChannelUsageQueryConfig;
        let mut record = auto_sync_channel();
        record.id = "custom-usage-auto".to_string();
        record.auto_sync_models = false;
        record.usage_query = Some(CustomChannelUsageQueryConfig {
            enabled: config_enabled,
            template_id: "deepseek".to_string(),
            auto_refresh_minutes,
            ..Default::default()
        });
        record
    }

    fn cached_usage_record(last_attempt: Option<&str>, updated_at: &str) -> ChannelQuotaRecord {
        use crate::plugins::channel_usage::types::ChannelKeyQuotaSnapshot;
        let entries = match last_attempt {
            Some(last_attempt) => vec![ChannelKeyQuotaSnapshot {
                key_ref: "0123456789abcdef".to_string(),
                last_attempt_at: last_attempt.to_string(),
                ..Default::default()
            }],
            None => Vec::new(),
        };
        ChannelQuotaRecord {
            channel_id: "custom-usage-auto".to_string(),
            account_scope: false,
            entries,
            updated_at: updated_at.to_string(),
        }
    }

    #[test]
    fn custom_channel_usage_refresh_due_respects_config_and_cache_timestamps() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let record = usage_refresh_channel(true, 30);
        assert!(
            custom_channel_usage_refresh_due(&record, None, now),
            "no cached record means never queried"
        );

        let recent = cached_usage_record(
            Some(&(now - chrono::Duration::minutes(29)).to_rfc3339()),
            &now.to_rfc3339(),
        );
        assert!(!custom_channel_usage_refresh_due(&record, Some(&recent), now));

        let due = cached_usage_record(
            Some(&(now - chrono::Duration::minutes(30)).to_rfc3339()),
            &now.to_rfc3339(),
        );
        assert!(custom_channel_usage_refresh_due(&record, Some(&due), now));

        // Falls back to the record timestamp when there are no entries.
        let no_entries = cached_usage_record(
            None,
            &(now - chrono::Duration::minutes(31)).to_rfc3339(),
        );
        assert!(custom_channel_usage_refresh_due(&record, Some(&no_entries), now));

        // Unparseable timestamps are treated as never queried.
        let bad_timestamp = cached_usage_record(Some("not-a-date"), "bad");
        assert!(custom_channel_usage_refresh_due(&record, Some(&bad_timestamp), now));

        let disabled_config = usage_refresh_channel(false, 30);
        assert!(!custom_channel_usage_refresh_due(&disabled_config, None, now));

        let zero_interval = usage_refresh_channel(true, 0);
        assert!(!custom_channel_usage_refresh_due(&zero_interval, None, now));

        let mut disabled_channel = usage_refresh_channel(true, 30);
        disabled_channel.enabled = false;
        assert!(!custom_channel_usage_refresh_due(&disabled_channel, None, now));

        let mut no_config = auto_sync_channel();
        no_config.usage_query = None;
        assert!(!custom_channel_usage_refresh_due(&no_config, None, now));
    }

    #[tokio::test]
    async fn auto_usage_refresh_without_candidates_does_not_create_network_state() {
        let root = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = PluginManager::new(db, root.path().to_path_buf());
        custom_channels::create_custom_channel(
            manager.db(),
            custom_channels::CustomChannelCreateInput {
                name: "No Usage Config".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://api.example.com".to_string(),
                api_key: "sk-test-1234567890".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: Vec::new(),
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("create channel");
        maybe_auto_refresh_custom_channel_usage(&manager, None).await;
        assert!(
            !manager.paths().custom_channel_quotas_path().exists(),
            "no candidate must not write cache or make requests"
        );
    }

    fn market_source_for_test(
        id: &str,
        enabled: bool,
        last_synced_at: Option<String>,
    ) -> MarketSourceRecord {
        MarketSourceRecord {
            id: id.to_string(),
            name: id.to_string(),
            url: "https://example.com/registry.json".to_string(),
            enabled,
            last_synced_at,
            ..MarketSourceRecord::default()
        }
    }

    #[test]
    fn market_refresh_due_respects_enabled_staleness_and_failure_backoff() {
        let now = Utc::now();
        assert_eq!(MARKET_REFRESH_FAILURE_BACKOFF_SECS, 30 * 60);
        assert_eq!(market::MARKET_CACHE_TTL_SECS, 6 * 3600);
        let fresh_sync = Some((now - chrono::Duration::minutes(60)).to_rfc3339());

        let stale = market_source_for_test("stale", true, None);
        assert!(market_refresh_due(&stale, None, now));
        assert!(!market_refresh_due(
            &market_source_for_test("fresh", true, fresh_sync.clone()),
            None,
            now
        ));
        assert!(!market_refresh_due(
            &market_source_for_test("disabled", false, None),
            None,
            now
        ));

        let failed_29m = Some(now - chrono::Duration::minutes(29));
        assert!(market_refresh_backoff_active(failed_29m, now));
        assert!(!market_refresh_due(&stale, failed_29m, now));

        let failed_31m = Some(now - chrono::Duration::minutes(31));
        assert!(!market_refresh_backoff_active(failed_31m, now));
        assert!(market_refresh_due(&stale, failed_31m, now));

        let failed_exactly_30m = Some(now - chrono::Duration::seconds(MARKET_REFRESH_FAILURE_BACKOFF_SECS));
        assert!(!market_refresh_backoff_active(failed_exactly_30m, now));
        assert!(market_refresh_due(&stale, failed_exactly_30m, now));

        // A failure inside the window still does not make a fresh or disabled
        // source due.
        assert!(!market_refresh_due(
            &market_source_for_test("fresh", true, fresh_sync),
            failed_29m,
            now
        ));
        assert!(!market_refresh_due(
            &market_source_for_test("disabled", false, None),
            failed_29m,
            now
        ));
    }

    #[tokio::test]
    async fn stale_markets_refresh_in_background_and_failures_back_off() {
        use crate::plugins::dist::test_http_server::{self, TestReply};
        use crate::plugins::types::PluginSettings;

        let root = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = PluginManager::new(db.clone(), root.path().to_path_buf());
        let mut settings = PluginSettings::default();
        settings.follow_app_proxy = false;
        store::save_plugin_settings(&db, &settings).unwrap();

        // Materialize the built-in markets and mark them fresh so only the
        // custom sources below are due.
        for mut source in store::list_market_sources(&db).unwrap() {
            source.last_synced_at = Some(Utc::now().to_rfc3339());
            source.last_error = None;
            store::upsert_market_source(&db, &source).unwrap();
        }

        let healthy_server = test_http_server::start(vec![TestReply::Body(
            br#"{"version":1,"plugins":[{"package":"demo-pkg","name":"Demo"}]}"#.to_vec(),
        )])
        .await;
        let failing_server =
            test_http_server::start(vec![TestReply::Status(404)]).await;
        store::upsert_market_source(
            &db,
            &MarketSourceRecord {
                id: "healthy-market".to_string(),
                name: "Healthy".to_string(),
                url: format!("{}/registry.json", healthy_server.base_url),
                enabled: true,
                ..MarketSourceRecord::default()
            },
        )
        .unwrap();
        store::upsert_market_source(
            &db,
            &MarketSourceRecord {
                id: "failing-market".to_string(),
                name: "Failing".to_string(),
                url: format!("{}/registry.json", failing_server.base_url),
                enabled: true,
                ..MarketSourceRecord::default()
            },
        )
        .unwrap();

        maybe_refresh_stale_markets(&manager, None).await;

        let healthy = store::get_market_source(&db, "healthy-market")
            .unwrap()
            .unwrap();
        assert_eq!(healthy.plugin_count, 1);
        assert!(healthy.last_synced_at.is_some());
        assert_eq!(healthy.last_error, None);
        assert!(manager
            .paths()
            .market_cache_path("healthy-market")
            .exists());
        assert_eq!(healthy_server.hits(), 1);

        let failing = store::get_market_source(&db, "failing-market")
            .unwrap()
            .unwrap();
        assert_eq!(failing.plugin_count, 0);
        assert_eq!(
            failing.last_synced_at, None,
            "a failed refresh must not look like a fresh sync"
        );
        assert!(failing
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("404")));
        assert!(!manager
            .paths()
            .market_cache_path("failing-market")
            .exists());
        assert_eq!(failing_server.hits(), 1);

        // A second pass refreshes neither: the healthy market is fresh and the
        // failing one is backed off.
        maybe_refresh_stale_markets(&manager, None).await;
        assert_eq!(healthy_server.hits(), 1);
        assert_eq!(failing_server.hits(), 1);

        healthy_server.abort();
        failing_server.abort();
    }
}
