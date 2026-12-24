//! Shared background scheduler for remote resource caches.
//!
//! Desktop and the headless Docker server both start this loop once per
//! process. It delays the first pass to avoid racing startup traffic, then
//! refreshes the five remote resource caches every 12 hours while skipping
//! caches that are still fresh. Successful refreshes emit
//! [`REMOTE_RESOURCES_REFRESHED_EVENT`] so connected panels can reload their
//! local cache state without issuing another network request.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use crate::coding::open_code::free_models::{self, EffectiveModelsDevCatalog};
use crate::coding::preset_models;
use crate::coding::proxy_gateway::provider_profiles;
use crate::db::model_pricing_seed;
use crate::db::SqliteDbState;
use crate::host::{async_runtime, AppHandle, Emitter, Manager};

pub const REMOTE_RESOURCES_REFRESHED_EVENT: &str = "remote-resources-refreshed";

/// Delay the first pass after startup so cold-start traffic settles first.
const INITIAL_DELAY: Duration = Duration::from_secs(60);
/// Periodic refresh interval for all remote resource caches.
const REFRESH_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
/// Skip a cache file whose mtime is newer than this window.
const FRESH_CACHE_SKIP_WINDOW: Duration = Duration::from_secs(5 * 60);
/// The larger models.dev catalog only refreshes once its timestamp is older
/// than six hours.
const MODELS_DEV_FRESH_WINDOW: Duration = Duration::from_secs(6 * 60 * 60);

static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the shared remote-resource refresh loop once per process.
pub fn start(app: AppHandle) {
    if STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    async_runtime::spawn(async move {
        tokio::time::sleep(INITIAL_DELAY).await;
        run_refresh_pass(&app).await;

        loop {
            tokio::time::sleep(REFRESH_INTERVAL).await;
            run_refresh_pass(&app).await;
        }
    });
}

/// Whether a cache file exists and was modified within the skip window.
///
/// Future mtimes (clock skew) are treated as fresh to avoid refresh loops.
fn cache_file_is_fresh(path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < FRESH_CACHE_SKIP_WINDOW,
        Err(_) => true,
    }
}

/// Whether the effective models.dev catalog came from a recent on-disk cache.
fn is_models_dev_catalog_fresh(catalog: &EffectiveModelsDevCatalog) -> bool {
    if catalog.source != "cache" {
        return false;
    }
    let Some(updated_at) = catalog.updated_at.as_deref() else {
        return false;
    };
    let Ok(updated_at) = chrono::DateTime::parse_from_rfc3339(updated_at) else {
        return false;
    };
    let age =
        chrono::Utc::now().signed_duration_since(updated_at.with_timezone(&chrono::Utc));
    let fresh_window = chrono::Duration::from_std(MODELS_DEV_FRESH_WINDOW)
        .expect("MODELS_DEV_FRESH_WINDOW must fit in chrono::Duration");
    age < fresh_window
}

async fn run_refresh_pass(app: &AppHandle) {
    let Some(db_state) = app.try_state::<SqliteDbState>() else {
        log::warn!(
            "[ResourceRefresh] SqliteDbState not ready; skipping remote resource refresh pass"
        );
        return;
    };
    let db = db_state.inner();
    let mut refreshed: Vec<&'static str> = Vec::new();

    let preset_cache_path = preset_models::get_preset_models_cache_path();
    if cache_file_is_fresh(preset_cache_path.as_deref()) {
        log::debug!("[ResourceRefresh] Skipping fresh preset_models cache");
    } else {
        match preset_models::refresh_remote_preset_models_from_default(db).await {
            Ok(true) => {
                log::info!("[ResourceRefresh] Refreshed remote resource preset_models");
                refreshed.push("preset_models");
            }
            Ok(false) => {
                log::warn!(
                    "[ResourceRefresh] preset_models fetched but cache was not written; skipping broadcast"
                );
            }
            Err(error) => {
                log::warn!("[ResourceRefresh] Failed to refresh preset_models: {error}");
            }
        }
    }

    let non_chat_cache_path = preset_models::get_non_chat_preset_models_cache_path();
    if cache_file_is_fresh(non_chat_cache_path.as_deref()) {
        log::debug!("[ResourceRefresh] Skipping fresh non_chat_preset_models cache");
    } else {
        match preset_models::refresh_remote_non_chat_preset_models_from_default(db).await {
            Ok(true) => {
                log::info!("[ResourceRefresh] Refreshed remote resource non_chat_preset_models");
                refreshed.push("non_chat_preset_models");
            }
            Ok(false) => {
                log::warn!(
                    "[ResourceRefresh] non_chat_preset_models fetched but cache was not written; skipping broadcast"
                );
            }
            Err(error) => {
                log::warn!(
                    "[ResourceRefresh] Failed to refresh non_chat_preset_models: {error}"
                );
            }
        }
    }

    let profiles_cache_path = provider_profiles::get_gateway_provider_profiles_cache_path();
    if cache_file_is_fresh(profiles_cache_path.as_deref()) {
        log::debug!("[ResourceRefresh] Skipping fresh gateway_provider_profiles cache");
    } else {
        match provider_profiles::refresh_remote_gateway_provider_profiles_from_default(db).await {
            Ok(true) => {
                log::info!(
                    "[ResourceRefresh] Refreshed remote resource gateway_provider_profiles"
                );
                refreshed.push("gateway_provider_profiles");
            }
            Ok(false) => {
                log::warn!(
                    "[ResourceRefresh] gateway_provider_profiles fetched but cache was not written; skipping broadcast"
                );
            }
            Err(error) => {
                log::warn!(
                    "[ResourceRefresh] Failed to refresh gateway_provider_profiles: {error}"
                );
            }
        }
    }

    let pricing_cache_path = model_pricing_seed::get_model_pricing_cache_path();
    if cache_file_is_fresh(pricing_cache_path.as_deref()) {
        log::debug!("[ResourceRefresh] Skipping fresh model_pricing cache");
    } else {
        match model_pricing_seed::fetch_remote_model_pricing(db).await {
            Ok(_) => {
                log::info!("[ResourceRefresh] Refreshed remote resource model_pricing");
                refreshed.push("model_pricing");
            }
            Err(error) => {
                log::warn!("[ResourceRefresh] Failed to refresh model_pricing: {error}");
            }
        }
    }

    let models_dev_fresh = free_models::load_effective_models_dev_catalog()
        .as_ref()
        .is_some_and(is_models_dev_catalog_fresh);
    if models_dev_fresh {
        log::debug!("[ResourceRefresh] Skipping fresh models_dev_catalog cache");
    } else {
        match free_models::refresh_models_dev_catalog_cache(db).await {
            Ok(_) => {
                log::info!("[ResourceRefresh] Refreshed remote resource models_dev_catalog");
                refreshed.push("models_dev_catalog");
            }
            Err(error) => {
                log::warn!(
                    "[ResourceRefresh] Failed to refresh models_dev_catalog: {error}"
                );
            }
        }
    }

    if !refreshed.is_empty() {
        log::info!(
            "[ResourceRefresh] Refreshed remote resources: {}",
            refreshed.join(", ")
        );
        let _ = app.emit(REMOTE_RESOURCES_REFRESHED_EVENT, &refreshed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    fn models_dev_catalog(
        source: &'static str,
        updated_at: Option<String>,
    ) -> EffectiveModelsDevCatalog {
        EffectiveModelsDevCatalog {
            providers: json!({}),
            source,
            updated_at,
        }
    }

    #[test]
    fn cache_file_freshness_skips_recent_and_refreshes_missing_or_stale() {
        let directory = tempfile::tempdir().expect("create temp dir");
        let path = directory.path().join("cache.json");

        assert!(!cache_file_is_fresh(None));
        assert!(!cache_file_is_fresh(Some(path.as_path())));

        let file = File::create(&path).expect("create cache file");
        assert!(cache_file_is_fresh(Some(path.as_path())));

        let stale = SystemTime::now()
            .checked_sub(FRESH_CACHE_SKIP_WINDOW + Duration::from_secs(1))
            .expect("stale timestamp");
        file.set_modified(stale).expect("set stale mtime");
        assert!(!cache_file_is_fresh(Some(path.as_path())));

        let future = SystemTime::now() + Duration::from_secs(3600);
        file.set_modified(future).expect("set future mtime");
        assert!(cache_file_is_fresh(Some(path.as_path())));
    }

    #[test]
    fn models_dev_freshness_handles_bundled_recent_stale_and_invalid_timestamps() {
        let recent = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let stale = (chrono::Utc::now() - chrono::Duration::hours(7)).to_rfc3339();

        assert!(is_models_dev_catalog_fresh(&models_dev_catalog(
            "cache",
            Some(recent),
        )));
        assert!(!is_models_dev_catalog_fresh(&models_dev_catalog(
            "cache",
            Some(stale),
        )));
        assert!(!is_models_dev_catalog_fresh(&models_dev_catalog(
            "bundled",
            Some(chrono::Utc::now().to_rfc3339()),
        )));
        assert!(!is_models_dev_catalog_fresh(&models_dev_catalog(
            "cache",
            None,
        )));
        assert!(!is_models_dev_catalog_fresh(&models_dev_catalog(
            "cache",
            Some("not-a-timestamp".to_string()),
        )));
        assert!(is_models_dev_catalog_fresh(&models_dev_catalog(
            "cache",
            Some((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()),
        )));
    }

    #[test]
    fn refresh_interval_and_delay_constants_match_contract() {
        assert_eq!(REFRESH_INTERVAL, Duration::from_secs(12 * 60 * 60));
        assert_eq!(INITIAL_DELAY, Duration::from_secs(60));
        assert_eq!(FRESH_CACHE_SKIP_WINDOW, Duration::from_secs(5 * 60));
        assert_eq!(MODELS_DEV_FRESH_WINDOW, Duration::from_secs(6 * 60 * 60));
        assert_eq!(
            REMOTE_RESOURCES_REFRESHED_EVENT,
            "remote-resources-refreshed"
        );
    }
}
