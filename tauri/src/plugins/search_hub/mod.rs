//! Magpie Search/Read aggregation engine for plugin web search APIs.
//!
//! Provider plugins may export a `search` hook
//! (`{search: {<id>: {name, keysURL, keyOptional, url, execute, read?}}}`). The
//! Bun host lists those definitions in its `init` reply (via `host.js`'s
//! `searchList`) and runs one entry through its `search` / `read` RPCs. This
//! module merges that discovery with the persisted `PluginSearchConfig` and
//! implements the `search-x`-style router: three routing modes, RRF fusion with
//! URL-based deduplication, a bounded in-process query cache, parallel page
//! fetching with channel fallback, and the MCP output budget consumed by
//! `tools_mcp`.

pub mod budget;
pub mod cache;
pub mod router;
pub mod types;
pub mod url_guard;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::bun_host::{PluginReadReply, PluginSearchReply, PluginSearchSet};
use super::gateway_bridge;
use super::store;
use super::types::InstalledPluginRecord;
use super::PluginManagerState;

pub use budget::{
    cap_fetch_response, cap_search_response, dynamic_fetch_page_cap, serialized_chars,
    truncate_chars,
};
pub use cache::QueryCache;
pub use router::{
    clean_url, execute_fetch, execute_search, normalize_url, rrf_merge, SearchBackend,
    SearchBackendFuture,
};
pub use url_guard::{
    fetch_url_target, is_public_ip, normalize_host, validate_fetch_url, FetchTarget,
    DNS_LOOKUP_TIMEOUT,
};
pub use types::*;

/// Process-wide owner of the plugin web search query cache.
#[derive(Default)]
pub struct SearchHubRuntime {
    cache: QueryCache,
}

impl SearchHubRuntime {
    pub fn new() -> Self {
        Self {
            cache: QueryCache::new(),
        }
    }

    pub fn cache(&self) -> &QueryCache {
        &self.cache
    }

    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub fn clear_cache(&self) -> usize {
        self.cache.clear()
    }
}

fn plugin_display_name(record: &InstalledPluginRecord) -> String {
    if record.display_name.trim().is_empty() {
        record.package_name.clone()
    } else {
        record.display_name.clone()
    }
}

/// Modes a freshly discovered source defaults to: the plugin's declared
/// `defaultModes` filtered to known modes, or every mode when none is valid.
pub(crate) fn default_source_modes(declared: &[String]) -> Vec<String> {
    let mut modes: Vec<String> = Vec::new();
    for raw in declared {
        let mode = raw.trim().to_ascii_lowercase();
        if SEARCH_MODES.contains(&mode.as_str()) && !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    if modes.is_empty() {
        all_search_modes()
    } else {
        modes
    }
}

/// Discover search sources from the Bun host's cached `init` reply and merge
/// each with its persisted per-source override.
///
/// Sources the user never configured default to enabled, a 15 second timeout,
/// the modes the plugin declared in `defaultModes` (all three when omitted),
/// fallback-only only when the plugin declared `defaultFallbackOnly`, and the
/// plugin's `readPriority` / `searches` flags. Their `order` is appended after
/// the highest saved order so a newly installed plugin never jumps ahead of an
/// existing arrangement.
///
/// A source with `noKey: true` (`key: false` in the hook) shares
/// `keyOptional`'s ready-without-a-Key semantics; `no_key` stays separate so
/// the UI can hide its Key / URL inputs.
pub async fn discover_sources(
    manager: &PluginManagerState,
    config: &PluginSearchConfig,
) -> Result<Vec<SearchSource>, String> {
    let sets = manager.host().list_searches().await?;
    let records = store::list_installed_plugins(manager.db())?;
    Ok(discover_sources_from(&sets, &records, config))
}

fn discover_sources_from(
    sets: &[PluginSearchSet],
    records: &[InstalledPluginRecord],
    config: &PluginSearchConfig,
) -> Vec<SearchSource> {
    let by_spec: HashMap<&str, &InstalledPluginRecord> = records
        .iter()
        .map(|record| (record.spec.as_str(), record))
        .collect();
    let saved: HashMap<&str, &PluginSearchSourceConfig> = config
        .sources
        .iter()
        .map(|source| (source.source_key.as_str(), source))
        .collect();
    let mut next_new_order = config
        .sources
        .iter()
        .map(|source| source.order)
        .max()
        .map(|order| order.saturating_add(1))
        .unwrap_or(0);
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut sources = Vec::new();

    for set in sets {
        let record = by_spec.get(set.spec.as_str()).copied();
        let plugin_id = record
            .map(|record| record.id.clone())
            .unwrap_or_else(|| set.spec.clone());
        let plugin_name = record
            .map(plugin_display_name)
            .unwrap_or_else(|| set.spec.clone());
        for search in &set.searches {
            let source_key = format!("{plugin_id}:{}", search.id);
            if !seen_keys.insert(source_key.clone()) {
                continue;
            }
            let (enabled, fallback_only, order, timeout_secs, modes) =
                match saved.get(source_key.as_str()) {
                    Some(saved) => (
                        saved.enabled,
                        saved.fallback_only,
                        saved.order,
                        saved.timeout_secs,
                        saved.modes.clone(),
                    ),
                    None => {
                        let order = next_new_order;
                        next_new_order = next_new_order.saturating_add(1);
                        (
                            true,
                            search.default_fallback_only,
                            order,
                            DEFAULT_SOURCE_TIMEOUT_SECS,
                            default_source_modes(&search.default_modes),
                        )
                    }
                };
            sources.push(SearchSource {
                plugin_spec: set.spec.clone(),
                plugin_id: plugin_id.clone(),
                plugin_name: plugin_name.clone(),
                search_id: search.id.clone(),
                name: search.name.clone(),
                description: String::new(),
                reads: search.reads,
                searches: search.searches,
                read_priority: search.read_priority,
                key_optional: search.key_optional || search.no_key,
                no_key: search.no_key,
                need_url: search.need_url,
                keys_url: search.keys_url.clone(),
                provider_id: search.auth.clone(),
                source_key,
                enabled,
                fallback_only,
                order,
                timeout_secs,
                modes,
            });
        }
    }

    // Display / routing order: ascending `order`, ties keep discovery order
    // (stable sort).
    sources.sort_by_key(|source| source.order);
    sources
}

fn format_refused(status: u16, error: &str) -> String {
    let message = error.trim();
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("{message} (HTTP {status})")
    }
}

/// The production [`SearchBackend`]: forwards one source to the Bun host's
/// `search` / `read` RPCs. Sources that sign in as a provider (`providerId`)
/// run as the provider's first enabled account.
pub struct HostSearchBackend {
    manager: PluginManagerState,
}

impl HostSearchBackend {
    pub fn new(manager: PluginManagerState) -> Self {
        Self { manager }
    }

    fn account_for_source(&self, source: &SearchSource) -> Result<Option<String>, String> {
        let provider_id = source.provider_id.trim();
        if provider_id.is_empty() {
            return Ok(None);
        }
        let accounts = gateway_bridge::enabled_accounts(&self.manager, provider_id)?;
        accounts
            .into_iter()
            .next()
            .map(Some)
            .ok_or_else(|| format!("not signed in to {provider_id}"))
    }
}

impl SearchBackend for HostSearchBackend {
    fn search<'a>(
        &'a self,
        source: &'a SearchSource,
        query: &'a str,
        limit: usize,
        timeout: Duration,
    ) -> SearchBackendFuture<'a, Result<Vec<SearchPage>, String>> {
        Box::pin(async move {
            let account = self.account_for_source(source)?;
            let timeout_ms = (timeout.as_millis() as u64).max(1);
            let reply = self
                .manager
                .host()
                .run_search(
                    &source.plugin_spec,
                    &source.search_id,
                    query,
                    limit,
                    "",
                    "",
                    account.as_deref(),
                    timeout_ms,
                )
                .await?;
            match reply {
                PluginSearchReply::Pages(pages) => Ok(pages
                    .into_iter()
                    .map(|page| SearchPage {
                        title: page.title,
                        url: page.url,
                        content: page.text,
                        published_at: Some(page.age).filter(|age| !age.trim().is_empty()),
                    })
                    .collect()),
                PluginSearchReply::Refused { status, error } => {
                    Err(format_refused(status, &error))
                }
            }
        })
    }

    fn read<'a>(
        &'a self,
        source: &'a SearchSource,
        url: &'a str,
        timeout: Duration,
    ) -> SearchBackendFuture<'a, Result<ReadPage, String>> {
        Box::pin(async move {
            let account = self.account_for_source(source)?;
            let timeout_ms = (timeout.as_millis() as u64).max(1);
            let reply = self
                .manager
                .host()
                .run_read(
                    &source.plugin_spec,
                    &source.search_id,
                    url,
                    "",
                    "",
                    account.as_deref(),
                    timeout_ms,
                )
                .await?;
            match reply {
                PluginReadReply::Page(page) => Ok(ReadPage {
                    title: page.title,
                    url: page.url,
                    content: page.text,
                }),
                PluginReadReply::Refused { status, error } => {
                    Err(format_refused(status, &error))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::bun_host::{PluginSearchDef, PluginSearchSet};

    #[test]
    fn default_source_modes_filter_declared_modes_and_fallback_to_all() {
        assert_eq!(
            default_source_modes(&[" FULL ".to_string(), "full".to_string(), "fast".to_string()]),
            vec!["full".to_string(), "fast".to_string()]
        );
        assert_eq!(
            default_source_modes(&[]),
            vec!["fast".to_string(), "balanced".to_string(), "full".to_string()]
        );
        assert_eq!(
            default_source_modes(&["turbo".to_string(), "".to_string()]),
            vec!["fast".to_string(), "balanced".to_string(), "full".to_string()]
        );
    }

    fn search_def(id: &str, key_optional: bool, no_key: bool) -> PluginSearchDef {
        PluginSearchDef {
            id: id.to_string(),
            name: id.to_string(),
            keys_url: String::new(),
            key_optional,
            no_key,
            need_url: false,
            auth: String::new(),
            searches: true,
            reads: false,
            default_fallback_only: false,
            default_modes: Vec::new(),
            read_priority: false,
        }
    }

    #[test]
    fn discover_sources_treats_no_key_as_keyless_and_keeps_the_flag() {
        let sets = vec![PluginSearchSet {
            spec: "demo".to_string(),
            searches: vec![
                search_def("keyless", false, true),
                search_def("optional", true, false),
                search_def("keyed", false, false),
            ],
        }];
        let config = PluginSearchConfig::default();
        let sources = discover_sources_from(&sets, &[], &config);
        let by_id = |id: &str| {
            sources
                .iter()
                .find(|source| source.search_id == id)
                .unwrap_or_else(|| panic!("missing source {id}"))
        };

        let keyless = by_id("keyless");
        assert!(keyless.no_key, "no_key is preserved for the UI");
        assert!(
            keyless.key_optional,
            "no_key shares key_optional's ready-without-a-key semantics"
        );
        let view = PluginSearchSourceView::from(keyless);
        assert!(view.no_key);
        assert!(view.key_optional);
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["noKey"], true);
        assert_eq!(value["keyOptional"], true);

        let optional = by_id("optional");
        assert!(!optional.no_key);
        assert!(optional.key_optional);

        let keyed = by_id("keyed");
        assert!(!keyed.no_key);
        assert!(!keyed.key_optional);
    }
}
