//! Search / page-read aggregation router, aligned with `search-x`.
//!
//! The router is deliberately pure: it receives resolved [`SearchSource`]
//! definitions plus a [`SearchBackend`] trait object, so routing, RRF fusion,
//! caching and fallback behaviour can be unit tested without a Bun process.
//!
//! Routing modes:
//! * `fast` — tries the mode's non-fallback sources serially in `order`, capped
//!   by `min(source.timeoutSecs, fastTimeoutSecs)` and `fastLimit`; the first
//!   source with at least one valid page wins.
//! * `balanced` / `full` — calls every participating non-fallback source
//!   concurrently and fuses the results with Reciprocal Rank Fusion.
//! * When every primary source fails or returns nothing, enabled
//!   `fallbackOnly` sources are tried serially until one yields results.
//! * An explicit `channels` list overrides the mode. Entries match by
//!   `sourceKey` (`pluginId:searchId`) or by `searchId`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::{Duration, Instant};

use futures_util::future::join_all;

use super::cache::QueryCache;
use super::types::{
    PluginSearchConfig, PluginWebFetchPage, PluginWebFetchRequest, PluginWebFetchResponse,
    PluginWebSearchError, PluginWebSearchHit, PluginWebSearchQueryResult, PluginWebSearchRequest,
    PluginWebSearchResponse, ReadPage, SearchPage, SearchSource, MODE_FAST, SEARCH_MODES,
};
use super::url_guard::{fetch_url_target, is_public_ip, validate_fetch_url, DNS_LOOKUP_TIMEOUT};

/// Reciprocal Rank Fusion constant (the usual default).
const RRF_K: f64 = 60.0;
/// A single search page's content is clipped to this many characters before
/// entering RRF, matching `search-x`'s search content guard.
const ROUTER_MAX_CONTENT_CHARS: usize = 8_000;
const MAX_QUERY_CHARS: usize = 4_000;
const MAX_LIMIT: usize = 100;
/// Explicit `channels` overrides never run more than this many queries.
const MAX_QUERIES: usize = 20;
/// A page shorter than this is treated as a failed extraction (typical of a
/// SPA that only returned navigation text) and the next reader source is tried.
pub const MIN_FETCH_CONTENT_CHARS: usize = 100;
/// Maximum URLs one fetch call accepts.
pub const MAX_FETCH_URLS: usize = 10;

/// Tracking / share query parameters stripped before URL dedup. Parameters that
/// may carry business meaning (`id`, `page`, `from`, `source`, ...) are kept.
const TRACKING_PARAMS: &[&str] = &[
    "spm",
    "scm",
    "spm_id_from",
    "fbclid",
    "gclid",
    "msclkid",
    "yclid",
    "igshid",
    "mc_cid",
    "mc_eid",
    "_hsenc",
    "_hsmi",
    "ref_src",
    "ref_url",
    "share_token",
    "share_source",
    "vd_source",
    "from_source",
    "isappinstalled",
    "mpshare",
    "chksm",
];

fn is_tracking_param(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    lowered.starts_with("utm_") || TRACKING_PARAMS.contains(&lowered.as_str())
}

/// Remove tracking query parameters and the fragment while keeping the rest of
/// the URL (including semantic parameters such as `?id=7`).
pub fn clean_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return trimmed.to_string();
    };
    let filtered: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !is_tracking_param(key))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if filtered.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(filtered);
    }
    parsed.set_fragment(None);
    parsed.to_string()
}

/// Dedup key for a URL: ignores scheme, leading `www.`, trailing slash,
/// fragment and tracking params; sorts the remaining query parameters; keeps
/// port, path case and semantic query parameters.
pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return trimmed.trim_end_matches('/').to_ascii_lowercase();
    };
    parsed.set_fragment(None);
    let host = parsed.host_str().unwrap_or_default();
    let host = host.strip_prefix("www.").unwrap_or(host);
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let path = parsed.path().trim_end_matches('/');
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !is_tracking_param(key))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if pairs.is_empty() {
        format!("{host}{port}{path}")
    } else {
        pairs.sort();
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer.extend_pairs(pairs);
        let query = serializer.finish();
        format!("{host}{port}{path}?{query}")
    }
}

fn merge_hit(existing: &mut PluginWebSearchHit, candidate: PluginWebSearchHit) {
    if candidate.content.chars().count() > existing.content.chars().count() {
        existing.content = candidate.content;
    }
    if candidate.title.chars().count() > existing.title.chars().count() {
        existing.title = candidate.title;
    }
    let existing_published_empty = existing
        .published_at
        .as_deref()
        .map(|value| value.trim().is_empty())
        .unwrap_or(true);
    if existing_published_empty {
        if let Some(published_at) = candidate.published_at {
            if !published_at.trim().is_empty() {
                existing.published_at = Some(published_at);
            }
        }
    }
    for source in candidate.sources {
        if !existing.sources.contains(&source) {
            existing.sources.push(source);
        }
    }
}

/// Fuse per-source result lists with Reciprocal Rank Fusion (`k = 60`).
///
/// Each source's order is its ranking (1-based). The same normalized URL seen
/// in different sources accumulates `1.0 / (60.0 + rank)` and merges its
/// sources list, longer content, longer (non-empty) title and first
/// non-empty `published_at`. Results are sorted by descending score; ties keep
/// first-seen order.
pub fn rrf_merge(per_channel: Vec<(String, Vec<SearchPage>)>) -> Vec<PluginWebSearchHit> {
    let mut first_seen_order: Vec<String> = Vec::new();
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut merged: HashMap<String, PluginWebSearchHit> = HashMap::new();

    for (source_key, pages) in per_channel {
        let mut seen_in_channel: HashSet<String> = HashSet::new();
        for (index, page) in pages.into_iter().enumerate() {
            let url = clean_url(&page.url);
            if url.trim().is_empty() {
                continue;
            }
            let key = normalize_url(&url);
            let rank = index + 1;
            if seen_in_channel.insert(key.clone()) {
                *scores.entry(key.clone()).or_insert(0.0) += 1.0 / (RRF_K + rank as f64);
            }
            let published_at = page
                .published_at
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let candidate = PluginWebSearchHit {
                title: page.title,
                url,
                content: page.content,
                published_at,
                sources: vec![source_key.clone()],
                score: 0.0,
            };
            match merged.get_mut(&key) {
                Some(existing) => merge_hit(existing, candidate),
                None => {
                    first_seen_order.push(key.clone());
                    merged.insert(key, candidate);
                }
            }
        }
    }

    let mut scored: Vec<(String, PluginWebSearchHit)> = first_seen_order
        .into_iter()
        .filter_map(|key| {
            let hit = merged.remove(&key)?;
            let score = scores.get(&key).copied().unwrap_or(0.0);
            Some((key, PluginWebSearchHit { score, ..hit }))
        })
        .collect();
    // Stable sort: equal scores keep first-seen order.
    scored.sort_by(|left, right| {
        right
            .1
            .score
            .partial_cmp(&left.1.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scored.into_iter().map(|(_, hit)| hit).collect()
}

// ---- backend abstraction ----------------------------------------------------

pub type SearchBackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The thing that actually runs one plugin search/read hook. Implementations
/// talk to the Bun host in production and return canned replies in tests.
pub trait SearchBackend: Send + Sync {
    fn search<'a>(
        &'a self,
        source: &'a SearchSource,
        query: &'a str,
        limit: usize,
        timeout: Duration,
    ) -> SearchBackendFuture<'a, Result<Vec<SearchPage>, String>>;

    fn read<'a>(
        &'a self,
        source: &'a SearchSource,
        url: &'a str,
        timeout: Duration,
    ) -> SearchBackendFuture<'a, Result<ReadPage, String>>;

    /// Resolve a non-literal host for the `web_fetch` SSRF guard. The default
    /// implementation performs a real DNS lookup (bounded by
    /// [`DNS_LOOKUP_TIMEOUT`]) so production hosts cannot bypass it; tests
    /// override it with fixed addresses to stay offline.
    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> SearchBackendFuture<'a, Result<Vec<IpAddr>, String>> {
        Box::pin(async move {
            let lookup = tokio::time::timeout(
                DNS_LOOKUP_TIMEOUT,
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(|_| {
                format!(
                    "DNS lookup for '{host}' timed out after {}s",
                    DNS_LOOKUP_TIMEOUT.as_secs()
                )
            })?;
            let addresses =
                lookup.map_err(|error| format!("Could not resolve '{host}': {error}"))?;
            Ok(addresses.map(|address| address.ip()).collect())
        })
    }
}

async fn call_search_with_timeout(
    backend: &dyn SearchBackend,
    source: &SearchSource,
    query: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<SearchPage>, String> {
    match tokio::time::timeout(timeout, backend.search(source, query, limit, timeout)).await {
        Ok(result) => result,
        Err(_) => Err(format!("timed out after {}s", timeout.as_secs())),
    }
}

fn normalize_channel_names(channels: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for raw in channels {
        let name = raw.trim();
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn valid_pages(pages: Vec<SearchPage>) -> Vec<SearchPage> {
    pages
        .into_iter()
        .filter(|page| !page.content.trim().is_empty() && !page.url.trim().is_empty())
        .map(|mut page| {
            page.content = super::budget::truncate_chars(&page.content, ROUTER_MAX_CONTENT_CHARS);
            page
        })
        .collect()
}

fn ordered_sources<'a>(sources: impl Iterator<Item = &'a SearchSource>) -> Vec<SearchSource> {
    let mut ordered: Vec<SearchSource> = sources.cloned().collect();
    ordered.sort_by_key(|source| source.order);
    ordered
}

fn resolve_mode(requested: Option<&str>, default_mode: &str) -> Result<String, String> {
    let raw = requested
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .unwrap_or(default_mode);
    let mode = raw.trim().to_ascii_lowercase();
    if SEARCH_MODES.contains(&mode.as_str()) {
        Ok(mode)
    } else {
        Err(format!(
            "Invalid search mode '{raw}': expected fast, balanced or full"
        ))
    }
}

#[derive(Default)]
struct QueryOutcome {
    results: Vec<PluginWebSearchHit>,
    channels: Vec<String>,
    channel_elapsed_ms: HashMap<String, u64>,
    errors: Vec<PluginWebSearchError>,
}

async fn run_parallel(
    outcome: &mut QueryOutcome,
    selected: &[SearchSource],
    query: &str,
    limit: usize,
    backend: &dyn SearchBackend,
) {
    let calls = selected.iter().map(|source| async move {
        let timeout = Duration::from_secs(source.timeout_secs.max(1));
        let started = Instant::now();
        let result = call_search_with_timeout(backend, source, query, limit, timeout).await;
        (
            source.source_key.clone(),
            started.elapsed().as_millis() as u64,
            result,
        )
    });
    let outcomes = join_all(calls).await;

    let mut per_channel: Vec<(String, Vec<SearchPage>)> = Vec::new();
    for (source_key, elapsed_ms, result) in outcomes {
        outcome.channel_elapsed_ms.insert(source_key.clone(), elapsed_ms);
        match result {
            Ok(pages) => {
                let pages = valid_pages(pages);
                if !pages.is_empty() {
                    outcome.channels.push(source_key.clone());
                    per_channel.push((source_key, pages));
                }
            }
            Err(error) => outcome.errors.push(PluginWebSearchError {
                channel: source_key,
                error,
            }),
        }
    }
    outcome.results = rrf_merge(per_channel);
}

/// Try sources one at a time until one returns at least one valid page.
/// Used both for the `fast` route and for serial `fallbackOnly` failover.
async fn run_serial(
    outcome: &mut QueryOutcome,
    selected: &[SearchSource],
    query: &str,
    limit: usize,
    backend: &dyn SearchBackend,
    timeout_cap_secs: Option<u64>,
) {
    for source in selected {
        let base_timeout = source.timeout_secs.max(1);
        let timeout_secs = match timeout_cap_secs {
            Some(cap) => base_timeout.min(cap),
            None => base_timeout,
        };
        let timeout = Duration::from_secs(timeout_secs);
        let started = Instant::now();
        let result = call_search_with_timeout(backend, source, query, limit, timeout).await;
        outcome
            .channel_elapsed_ms
            .insert(source.source_key.clone(), started.elapsed().as_millis() as u64);
        match result {
            Ok(pages) => {
                let pages = valid_pages(pages);
                if !pages.is_empty() {
                    outcome.channels.push(source.source_key.clone());
                    outcome.results = rrf_merge(vec![(source.source_key.clone(), pages)]);
                    break;
                }
            }
            Err(error) => outcome.errors.push(PluginWebSearchError {
                channel: source.source_key.clone(),
                error,
            }),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_query(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    backend: &dyn SearchBackend,
    query: &str,
    mode: &str,
    explicit_channels: Option<&[String]>,
    limit: usize,
    fast_serial: bool,
) -> PluginWebSearchQueryResult {
    let started = Instant::now();
    let mut outcome = QueryOutcome::default();

    if let Some(requested) = explicit_channels {
        let selected: Vec<SearchSource> = sources
            .iter()
            .filter(|source| {
                source.enabled
                    && source.searches
                    && requested
                        .iter()
                        .any(|name| source.matches_name(name))
            })
            .cloned()
            .collect();
        if selected.is_empty() {
            outcome.errors.push(PluginWebSearchError {
                channel: "router".to_string(),
                error: "No enabled search sources match the requested channels".to_string(),
            });
        } else {
            run_parallel(&mut outcome, &selected, query, limit, backend).await;
            if outcome.results.is_empty() {
                let fallback = ordered_sources(sources.iter().filter(|source| {
                    source.enabled
                        && source.searches
                        && source.fallback_only
                        && !selected
                            .iter()
                            .any(|picked| picked.source_key == source.source_key)
                }));
                run_serial(&mut outcome, &fallback, query, limit, backend, None).await;
            }
        }
    } else if fast_serial {
        let fast_timeout_cap = config.fast_timeout_secs.max(1);
        let selected = ordered_sources(
            sources
                .iter()
                .filter(|source| {
                    source.enabled
                        && source.searches
                        && !source.fallback_only
                        && source.modes_contains(MODE_FAST)
                }),
        );
        run_serial(
            &mut outcome,
            &selected,
            query,
            limit,
            backend,
            Some(fast_timeout_cap),
        )
        .await;
        if outcome.results.is_empty() {
            let fallback = ordered_sources(sources.iter().filter(|source| {
                source.enabled
                    && source.searches
                    && source.fallback_only
                    && source.modes_contains(MODE_FAST)
            }));
            run_serial(
                &mut outcome,
                &fallback,
                query,
                limit,
                backend,
                Some(fast_timeout_cap),
            )
            .await;
        }
        if outcome.channel_elapsed_ms.is_empty() && outcome.results.is_empty() {
            outcome.errors.push(PluginWebSearchError {
                channel: "fast".to_string(),
                error: "No enabled search sources are available for fast mode".to_string(),
            });
        }
    } else {
        let selected = ordered_sources(sources.iter().filter(|source| {
            source.enabled
                && source.searches
                && !source.fallback_only
                && source.modes_contains(mode)
        }));
        if !selected.is_empty() {
            run_parallel(&mut outcome, &selected, query, limit, backend).await;
        }
        if outcome.results.is_empty() {
            let fallback = ordered_sources(sources.iter().filter(|source| {
                source.enabled
                    && source.searches
                    && source.fallback_only
                    && source.modes_contains(mode)
            }));
            run_serial(&mut outcome, &fallback, query, limit, backend, None).await;
            if outcome.channel_elapsed_ms.is_empty() {
                outcome.errors.push(PluginWebSearchError {
                    channel: "router".to_string(),
                    error: format!("No enabled search sources are available for mode '{mode}'"),
                });
            }
        }
    }

    PluginWebSearchQueryResult {
        query: query.to_string(),
        results: outcome.results,
        channels: outcome.channels,
        channel_elapsed_ms: outcome.channel_elapsed_ms,
        cached: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        errors: outcome.errors,
        truncated: false,
        omitted_results: 0,
    }
}

/// Run a web search request through the router with query caching.
pub async fn execute_search(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    backend: &dyn SearchBackend,
    cache: &QueryCache,
    request: PluginWebSearchRequest,
) -> Result<PluginWebSearchResponse, String> {
    let started = Instant::now();
    let mode = resolve_mode(request.mode.as_deref(), &config.default_mode)?;
    if request.queries.is_empty() {
        return Err("At least one search query is required".to_string());
    }
    if request.queries.len() > MAX_QUERIES {
        return Err(format!("At most {MAX_QUERIES} search queries can run at once"));
    }
    for query in &request.queries {
        if query.trim().is_empty() {
            return Err("Search queries must not be blank".to_string());
        }
        if query.chars().count() > MAX_QUERY_CHARS {
            return Err(format!(
                "A search query must be at most {MAX_QUERY_CHARS} characters"
            ));
        }
    }

    let explicit_channels: Option<Vec<String>> = request
        .channels
        .as_deref()
        .map(normalize_channel_names)
        .filter(|names| !names.is_empty());
    let mut limit = request.limit.unwrap_or(config.default_limit).clamp(1, MAX_LIMIT);
    let fast_serial = mode == MODE_FAST && explicit_channels.is_none();
    if fast_serial {
        limit = limit.min(config.fast_limit.max(1));
    }
    let cache_scope = match &explicit_channels {
        Some(names) => {
            let mut sorted = names.clone();
            sorted.sort();
            sorted.dedup();
            sorted.join(",")
        }
        None => mode.clone(),
    };
    let no_cache = request.no_cache.unwrap_or(false);

    let mode_ref = mode.as_str();
    let explicit_ref = explicit_channels.as_deref();
    let calls = request.queries.iter().map(|query| {
        let cache_key = format!("{query}\u{1f}{cache_scope}\u{1f}{limit}");
        async move {
            if config.cache_enabled && !no_cache {
                if let Some(mut hit) = cache.get(&cache_key) {
                    hit.cached = true;
                    hit.elapsed_ms = 0;
                    hit.channel_elapsed_ms.clear();
                    return hit;
                }
            }
            let result = run_query(
                config,
                sources,
                backend,
                query.as_str(),
                mode_ref,
                explicit_ref,
                limit,
                fast_serial,
            )
            .await;
            if config.cache_enabled && !result.results.is_empty() && result.errors.is_empty() {
                cache.put(
                    cache_key,
                    result.clone(),
                    Duration::from_secs(config.cache_ttl_secs),
                    config.cache_max_entries,
                );
            }
            result
        }
    });
    let query_results = join_all(calls).await;

    Ok(PluginWebSearchResponse {
        mode,
        queries: query_results,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

// ---- page fetch -------------------------------------------------------------

fn fetch_candidates(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    explicit_channels: Option<&[String]>,
) -> Vec<SearchSource> {
    let enabled_readers: Vec<SearchSource> = sources
        .iter()
        .filter(|source| source.enabled && source.reads)
        .cloned()
        .collect();
    let mut candidates: Vec<SearchSource> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    match explicit_channels {
        Some(names) => {
            for name in names {
                if let Some(source) = enabled_readers
                    .iter()
                    .find(|source| source.matches_name(name))
                {
                    if seen.insert(source.source_key.clone()) {
                        candidates.push(source.clone());
                    }
                }
            }
        }
        None => {
            let mut configured: Vec<SearchSource> = Vec::new();
            for raw_name in &config.fetch_order {
                let name = raw_name.trim();
                if name.is_empty() {
                    continue;
                }
                if let Some(source) = enabled_readers
                    .iter()
                    .find(|source| source.matches_name(name))
                {
                    if seen.insert(source.source_key.clone()) {
                        configured.push(source.clone());
                    }
                }
            }
            let mut unlisted_priority: Vec<SearchSource> = Vec::new();
            let mut unlisted_ordinary: Vec<SearchSource> = Vec::new();
            for source in enabled_readers
                .iter()
                .filter(|source| !seen.contains(&source.source_key))
            {
                if source.read_priority {
                    unlisted_priority.push(source.clone());
                } else {
                    unlisted_ordinary.push(source.clone());
                }
            }
            // Specialized `readPriority` readers that are not explicitly listed
            // in `fetchOrder` are always tried before the general fetch order;
            // an explicitly listed priority reader keeps its explicit position.
            unlisted_priority.sort_by_key(|source| source.order);
            unlisted_ordinary.sort_by_key(|source| source.order);
            candidates.extend(unlisted_priority);
            candidates.extend(configured);
            candidates.extend(unlisted_ordinary);
        }
    }
    candidates
}

/// A `readPriority` source that throws `unsupported: …` does not handle this
/// URL (for example GitHub's issue/PR/release reader on an ordinary page), so
/// the fall-through to ordinary readers stays silent. The error only surfaces
/// when every reader failed.
fn is_unsupported_read_error(error: &str) -> bool {
    error
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("unsupported:")
}

async fn fetch_one(url: &str, candidates: &[SearchSource], backend: &dyn SearchBackend) -> PluginWebFetchPage {
    let started = Instant::now();
    let mut best: Option<(String, ReadPage)> = None;
    let mut best_length = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut unsupported_errors: Vec<String> = Vec::new();

    for source in candidates {
        let timeout = Duration::from_secs(source.timeout_secs.max(1));
        let outcome = tokio::time::timeout(timeout, backend.read(source, url, timeout)).await;
        match outcome {
            Ok(Ok(page)) => {
                let chars = page.content.chars().count();
                if page.content.trim().is_empty() {
                    continue;
                }
                if chars > best_length {
                    best_length = chars;
                    best = Some((source.source_key.clone(), page));
                }
                if best_length >= MIN_FETCH_CONTENT_CHARS {
                    break;
                }
            }
            Ok(Err(error)) => {
                let entry = format!("{}: {}", source.source_key, error);
                if source.read_priority && is_unsupported_read_error(&error) {
                    unsupported_errors.push(entry);
                } else {
                    errors.push(entry);
                }
            }
            Err(_) => errors.push(format!(
                "{}: timed out after {}s",
                source.source_key,
                timeout.as_secs()
            )),
        }
    }

    match best {
        Some((channel, page)) => {
            let page_url = page.url.trim();
            PluginWebFetchPage {
                url: if page_url.is_empty() {
                    url.to_string()
                } else {
                    page_url.to_string()
                },
                title: page.title,
                content: page.content,
                channel,
                elapsed_ms: started.elapsed().as_millis() as u64,
                truncated: false,
                error: None,
            }
        }
        None => PluginWebFetchPage {
            url: url.to_string(),
            title: String::new(),
            content: String::new(),
            channel: String::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            truncated: false,
            error: Some(if candidates.is_empty() {
                "No enabled sources support reading pages".to_string()
            } else if errors.is_empty() && unsupported_errors.is_empty() {
                "No content was extracted".to_string()
            } else if !errors.is_empty() {
                errors.join("; ")
            } else {
                unsupported_errors.join("; ")
            }),
        },
    }
}

/// Fetch every requested URL in parallel, falling back across reader sources.
pub async fn execute_fetch(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    backend: &dyn SearchBackend,
    request: PluginWebFetchRequest,
) -> Result<PluginWebFetchResponse, String> {
    let started = Instant::now();
    if request.urls.is_empty() {
        return Err("At least one URL is required".to_string());
    }
    if request.urls.len() > MAX_FETCH_URLS {
        return Err(format!(
            "At most {MAX_FETCH_URLS} URLs can be fetched at once"
        ));
    }
    let mut urls = Vec::with_capacity(request.urls.len());
    let mut targets = Vec::with_capacity(request.urls.len());
    for raw in &request.urls {
        let url = raw.trim();
        validate_fetch_url(url)?;
        targets.push(fetch_url_target(url)?);
        urls.push(url.to_string());
    }
    // Resolve every non-literal host concurrently; all resolved addresses must
    // be public before any plugin `read` hook receives a URL.
    let mut dns_checks = Vec::new();
    for (url, target) in urls.iter().zip(targets.iter()) {
        if target.is_ip_literal {
            continue;
        }
        dns_checks.push(async move {
            let addresses = backend.resolve_host(&target.host, target.port).await?;
            if addresses.is_empty() {
                return Err(format!(
                    "Host '{}' did not resolve to any address",
                    target.host
                ));
            }
            for address in addresses {
                if !is_public_ip(address) {
                    return Err(format!(
                        "Blocked URL '{url}': host '{}' resolves to non-public address {address}",
                        target.host
                    ));
                }
            }
            Ok(())
        });
    }
    for check in join_all(dns_checks).await {
        check?;
    }
    let explicit_channels: Option<Vec<String>> = request
        .channels
        .as_deref()
        .map(normalize_channel_names)
        .filter(|names| !names.is_empty());
    let candidates = fetch_candidates(config, sources, explicit_channels.as_deref());
    let calls = urls
        .iter()
        .map(|url| fetch_one(url, &candidates, backend));
    let pages = join_all(calls).await;
    Ok(PluginWebFetchResponse {
        pages,
        elapsed_ms: started.elapsed().as_millis() as u64,
        truncated: false,
        omitted_pages: 0,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::net::IpAddr;
    use std::sync::Mutex;

    use super::*;
    use crate::plugins::search_hub::types::{all_search_modes, PluginSearchSourceConfig};

    fn public_test_ip() -> IpAddr {
        IpAddr::from([93, 184, 216, 34])
    }

    #[derive(Clone)]
    enum SearchBehavior {
        Pages(Vec<SearchPage>),
        Error(String),
        Delay(Duration, Vec<SearchPage>),
        Empty,
    }

    #[derive(Clone)]
    enum ReadBehavior {
        Content(String),
        Error(String),
        EchoLong(String),
    }

    #[derive(Clone)]
    enum ResolveBehavior {
        Addresses(Vec<IpAddr>),
        Empty,
        Error(String),
        Delay(Duration, Vec<IpAddr>),
        Timeout(Duration),
    }

    #[derive(Clone, Debug)]
    struct SearchCall {
        source_key: String,
        query: String,
        limit: usize,
        timeout: Duration,
    }

    #[derive(Clone, Debug)]
    struct ReadCall {
        source_key: String,
        url: String,
        timeout: Duration,
    }

    struct MockBackend {
        search_behaviors: Mutex<HashMap<String, VecDeque<SearchBehavior>>>,
        read_behaviors: Mutex<HashMap<String, VecDeque<ReadBehavior>>>,
        resolve_behaviors: Mutex<HashMap<String, ResolveBehavior>>,
        search_calls: Mutex<Vec<SearchCall>>,
        read_calls: Mutex<Vec<ReadCall>>,
        resolve_calls: Mutex<Vec<(String, u16)>>,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                search_behaviors: Mutex::new(HashMap::new()),
                read_behaviors: Mutex::new(HashMap::new()),
                resolve_behaviors: Mutex::new(HashMap::new()),
                search_calls: Mutex::new(Vec::new()),
                read_calls: Mutex::new(Vec::new()),
                resolve_calls: Mutex::new(Vec::new()),
            }
        }

        fn with_search(self, source_key: &str, behaviors: Vec<SearchBehavior>) -> Self {
            self.search_behaviors
                .lock()
                .unwrap()
                .insert(source_key.to_string(), behaviors.into());
            self
        }

        fn with_read(self, source_key: &str, behaviors: Vec<ReadBehavior>) -> Self {
            self.read_behaviors
                .lock()
                .unwrap()
                .insert(source_key.to_string(), behaviors.into());
            self
        }

        fn with_resolve(self, host: &str, behavior: ResolveBehavior) -> Self {
            self.resolve_behaviors
                .lock()
                .unwrap()
                .insert(host.to_string(), behavior);
            self
        }

        fn next_search(&self, source_key: &str) -> SearchBehavior {
            let mut behaviors = self.search_behaviors.lock().unwrap();
            let queue = behaviors
                .get_mut(source_key)
                .unwrap_or_else(|| panic!("no search behavior for {source_key}"));
            if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue.front().cloned().unwrap_or(SearchBehavior::Empty)
            }
        }

        fn next_read(&self, source_key: &str) -> ReadBehavior {
            let mut behaviors = self.read_behaviors.lock().unwrap();
            let queue = behaviors
                .get_mut(source_key)
                .unwrap_or_else(|| panic!("no read behavior for {source_key}"));
            if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue.front().cloned().unwrap_or(ReadBehavior::Error("no mock".to_string()))
            }
        }

        fn search_calls(&self) -> Vec<SearchCall> {
            self.search_calls.lock().unwrap().clone()
        }

        fn read_calls(&self) -> Vec<ReadCall> {
            self.read_calls.lock().unwrap().clone()
        }

        fn resolve_calls(&self) -> Vec<(String, u16)> {
            self.resolve_calls.lock().unwrap().clone()
        }
    }

    impl SearchBackend for MockBackend {
        fn search<'a>(
            &'a self,
            source: &'a SearchSource,
            query: &'a str,
            limit: usize,
            timeout: Duration,
        ) -> SearchBackendFuture<'a, Result<Vec<SearchPage>, String>> {
            Box::pin(async move {
                self.search_calls.lock().unwrap().push(SearchCall {
                    source_key: source.source_key.clone(),
                    query: query.to_string(),
                    limit,
                    timeout,
                });
                match self.next_search(&source.source_key) {
                    SearchBehavior::Pages(pages) => Ok(pages),
                    SearchBehavior::Error(error) => Err(error),
                    SearchBehavior::Delay(duration, pages) => {
                        tokio::time::sleep(duration).await;
                        Ok(pages)
                    }
                    SearchBehavior::Empty => Ok(Vec::new()),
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
                self.read_calls.lock().unwrap().push(ReadCall {
                    source_key: source.source_key.clone(),
                    url: url.to_string(),
                    timeout,
                });
                match self.next_read(&source.source_key) {
                    ReadBehavior::Content(content) => Ok(ReadPage {
                        title: "mock".to_string(),
                        url: url.to_string(),
                        content,
                    }),
                    ReadBehavior::Error(error) => Err(error),
                    ReadBehavior::EchoLong(prefix) => Ok(ReadPage {
                        title: "mock".to_string(),
                        url: url.to_string(),
                        content: format!("{prefix} for {url} {}", "x".repeat(120)),
                    }),
                }
            })
        }

        fn resolve_host<'a>(
            &'a self,
            host: &'a str,
            port: u16,
        ) -> SearchBackendFuture<'a, Result<Vec<IpAddr>, String>> {
            Box::pin(async move {
                self.resolve_calls
                    .lock()
                    .unwrap()
                    .push((host.to_string(), port));
                let behavior = self
                    .resolve_behaviors
                    .lock()
                    .unwrap()
                    .get(host)
                    .cloned();
                match behavior {
                    Some(ResolveBehavior::Addresses(addresses)) => Ok(addresses),
                    Some(ResolveBehavior::Empty) => Ok(Vec::new()),
                    Some(ResolveBehavior::Error(error)) => Err(error),
                    Some(ResolveBehavior::Delay(duration, addresses)) => {
                        tokio::time::sleep(duration).await;
                        Ok(addresses)
                    }
                    Some(ResolveBehavior::Timeout(duration)) => {
                        tokio::time::sleep(duration).await;
                        Err(format!("DNS lookup for '{host}' timed out"))
                    }
                    None => Ok(vec![public_test_ip()]),
                }
            })
        }
    }

    struct DefaultResolveBackend;

    impl SearchBackend for DefaultResolveBackend {
        fn search<'a>(
            &'a self,
            _source: &'a SearchSource,
            _query: &'a str,
            _limit: usize,
            _timeout: Duration,
        ) -> SearchBackendFuture<'a, Result<Vec<SearchPage>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn read<'a>(
            &'a self,
            _source: &'a SearchSource,
            _url: &'a str,
            _timeout: Duration,
        ) -> SearchBackendFuture<'a, Result<ReadPage, String>> {
            Box::pin(async { Err("unused".to_string()) })
        }
    }

    fn page(title: &str, url: &str, content: &str) -> SearchPage {
        SearchPage {
            title: title.to_string(),
            url: url.to_string(),
            content: content.to_string(),
            published_at: None,
        }
    }

    fn source(source_key: &str, search_id: &str, order: usize) -> SearchSource {
        let plugin_id = source_key.split(':').next().unwrap_or("demo");
        SearchSource {
            plugin_spec: format!("pkg-{plugin_id}"),
            plugin_id: plugin_id.to_string(),
            plugin_name: plugin_id.to_string(),
            search_id: search_id.to_string(),
            name: search_id.to_string(),
            description: String::new(),
            reads: false,
            searches: true,
            read_priority: false,
            key_optional: false,
            no_key: false,
            need_url: false,
            keys_url: String::new(),
            provider_id: String::new(),
            source_key: source_key.to_string(),
            enabled: true,
            fallback_only: false,
            order,
            timeout_secs: 15,
            modes: all_search_modes(),
        }
    }

    fn reader(source_key: &str, order: usize) -> SearchSource {
        let search_id = source_key
            .split_once(':')
            .map(|(_, search_id)| search_id)
            .unwrap_or("read");
        let mut source = source(source_key, search_id, order);
        source.reads = true;
        source
    }

    fn fallback(mut source: SearchSource) -> SearchSource {
        source.fallback_only = true;
        source
    }

    fn config() -> PluginSearchConfig {
        PluginSearchConfig::default()
    }

    fn search_request(query: &str) -> PluginWebSearchRequest {
        PluginWebSearchRequest {
            queries: vec![query.to_string()],
            ..PluginWebSearchRequest::default()
        }
    }

    // ---- URL normalization & RRF ------------------------------------------

    #[test]
    fn strips_tracking_params_and_fragment() {
        assert_eq!(
            clean_url("https://example.com/a?utm_source=x&fbclid=1&id=7#part"),
            "https://example.com/a?id=7"
        );
        assert_eq!(
            clean_url("https://example.com/a?spm=abc"),
            "https://example.com/a"
        );
        assert_eq!(
            clean_url("https://example.com/a?gclid=1&utm_medium=cpc&page=2"),
            "https://example.com/a?page=2"
        );
    }

    #[test]
    fn normalize_ignores_scheme_www_slash_fragment_and_sorts_query() {
        assert_eq!(
            normalize_url("https://www.example.com/post/?utm_source=a#section"),
            normalize_url("http://example.com/post")
        );
        assert_eq!(
            normalize_url("https://example.com/item?b=2&a=1"),
            "example.com/item?a=1&b=2"
        );
        assert_eq!(
            normalize_url("https://example.com/item?utm_source=x&id=7&fbclid=y"),
            "example.com/item?id=7"
        );
        assert_eq!(
            normalize_url("https://www.example.com/"),
            normalize_url("http://example.com")
        );
    }

    #[test]
    fn normalize_keeps_port_and_path_case_distinct() {
        assert_ne!(
            normalize_url("https://example.com:8080/foo"),
            normalize_url("https://example.com/foo")
        );
        assert_ne!(
            normalize_url("https://example.com/Wiki/Foo"),
            normalize_url("https://example.com/wiki/foo")
        );
        assert_eq!(
            normalize_url("https://example.com/Wiki/Foo/"),
            normalize_url("https://example.com/Wiki/Foo")
        );
    }

    #[test]
    fn rrf_merges_same_page_keeps_longer_content_title_and_first_published_date() {
        let short = SearchPage {
            title: "Short".to_string(),
            url: "https://www.example.com/post/?utm_source=a".to_string(),
            content: "短摘要".to_string(),
            published_at: Some("2026-01-01".to_string()),
        };
        let long = SearchPage {
            title: "Longer and better title".to_string(),
            url: "http://example.com/post#section".to_string(),
            content: "这是一段更长的正文内容，应该被保留下来。".to_string(),
            published_at: Some("2026-02-02".to_string()),
        };
        let merged = rrf_merge(vec![
            ("a:search".to_string(), vec![short]),
            ("b:search".to_string(), vec![long]),
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "Longer and better title");
        assert_eq!(merged[0].content, "这是一段更长的正文内容，应该被保留下来。");
        assert_eq!(merged[0].published_at.as_deref(), Some("2026-01-01"));
        assert_eq!(merged[0].sources, vec!["a:search", "b:search"]);
        let expected_score = 1.0 / 61.0 + 1.0 / 61.0;
        assert!((merged[0].score - expected_score).abs() < 1e-9);
        assert_eq!(merged[0].url, "https://www.example.com/post/");
    }

    #[test]
    fn rrf_fusion_ranks_across_channels() {
        let channel_a = vec![
            page("X", "https://x.example.com/", "x content"),
            page("Y", "https://y.example.com/", "y content"),
            page("Z", "https://z.example.com/", "z"),
        ];
        let channel_b = vec![
            page("Z", "https://z.example.com/", "z content much longer"),
            page("X", "https://x.example.com/", "x"),
            page("W", "https://w.example.com/", "w"),
        ];
        let fused = rrf_merge(vec![
            ("a:search".to_string(), channel_a),
            ("b:search".to_string(), channel_b),
        ]);
        let urls: Vec<&str> = fused.iter().map(|hit| hit.url.as_str()).collect();
        // x=1/61+1/62 > z=1/63+1/61 > y=1/62 == w=1/62
        assert_eq!(
            urls,
            vec![
                "https://x.example.com/",
                "https://z.example.com/",
                "https://y.example.com/",
                "https://w.example.com/",
            ]
        );
        let z = fused
            .iter()
            .find(|hit| hit.url == "https://z.example.com/")
            .unwrap();
        assert_eq!(z.content, "z content much longer");
        assert_eq!(z.sources, vec!["a:search", "b:search"]);
        assert!((z.score - (1.0 / 63.0 + 1.0 / 61.0)).abs() < 1e-9);
        let y = fused
            .iter()
            .find(|hit| hit.url == "https://y.example.com/")
            .unwrap();
        assert_eq!(y.sources, vec!["a:search"]);
    }

    #[test]
    fn rrf_scores_each_url_once_per_channel_but_merges_content() {
        let fused = rrf_merge(vec![(
            "a:search".to_string(),
            vec![
                page("A", "https://example.com/", "short"),
                page("A longer", "https://www.example.com/", "much longer content"),
            ],
        )]);
        assert_eq!(fused.len(), 1);
        assert_eq!(fused[0].content, "much longer content");
        assert_eq!(fused[0].title, "A longer");
        assert!((fused[0].score - 1.0 / 61.0).abs() < 1e-9);
    }

    // ---- fast routing ------------------------------------------------------

    #[tokio::test]
    async fn fast_route_runs_sources_serially_and_stops_at_first_success() {
        let a = source("demo:a", "a", 0);
        let b = source("demo:b", "b", 1);
        let backend = MockBackend::new()
            .with_search("demo:a", vec![SearchBehavior::Error("boom".to_string())])
            .with_search(
                "demo:b",
                vec![SearchBehavior::Pages(vec![page("B", "https://b.example.com/", "b body")])],
            );
        let mut config = config();
        config.default_limit = 20;
        config.fast_limit = 10;
        config.fast_timeout_secs = 5;
        let cache = QueryCache::new();
        let request = PluginWebSearchRequest {
            queries: vec!["rust".to_string()],
            mode: Some("fast".to_string()),
            ..PluginWebSearchRequest::default()
        };

        let response = execute_search(&config, &[a, b], &backend, &cache, request)
            .await
            .unwrap();

        assert_eq!(response.mode, "fast");
        let query = &response.queries[0];
        assert_eq!(query.channels, vec!["demo:b"]);
        assert_eq!(query.results.len(), 1);
        assert_eq!(query.results[0].url, "https://b.example.com/");
        assert_eq!(query.results[0].sources, vec!["demo:b"]);
        assert_eq!(query.errors.len(), 1);
        assert_eq!(query.errors[0].channel, "demo:a");
        assert!(query.channel_elapsed_ms.contains_key("demo:a"));
        assert!(query.channel_elapsed_ms.contains_key("demo:b"));
        let calls = backend.search_calls();
        assert_eq!(
            calls.iter().map(|call| call.source_key.as_str()).collect::<Vec<_>>(),
            vec!["demo:a", "demo:b"]
        );
        assert_eq!(calls[0].query, "rust");
        assert_eq!(calls[0].limit, 10, "fast caps the per-source limit");
        assert_eq!(calls[0].timeout, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn fast_route_caps_timeout_and_limit_and_stops_after_first_result() {
        let first = source("demo:first", "first", 0);
        let later = source("demo:later", "later", 1);
        let backend = MockBackend::new()
            .with_search(
                "demo:first",
                vec![SearchBehavior::Pages(vec![SearchPage {
                    title: "F".to_string(),
                    url: "https://first.example.com/".to_string(),
                    content: "f".to_string(),
                    published_at: None,
                }])],
            )
            .with_search(
                "demo:later",
                vec![SearchBehavior::Pages(vec![page("L", "https://later.example.com/", "l")])],
            );
        let mut config = config();
        config.fast_timeout_secs = 5;
        config.fast_limit = 10;
        let cache = QueryCache::new();
        let request = PluginWebSearchRequest {
            queries: vec!["rust".to_string()],
            mode: Some("fast".to_string()),
            limit: Some(50),
            ..PluginWebSearchRequest::default()
        };

        let response = execute_search(&config, &[first, later], &backend, &cache, request)
            .await
            .unwrap();

        let query = &response.queries[0];
        assert_eq!(query.channels, vec!["demo:first"]);
        let calls = backend.search_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].limit, 10);
        assert_eq!(calls[0].timeout, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn fast_route_keeps_a_shorter_source_timeout() {
        let mut short = source("demo:short", "short", 0);
        short.timeout_secs = 2;
        let mut config = config();
        config.fast_timeout_secs = 5;
        let backend = MockBackend::new().with_search(
            "demo:short",
            vec![SearchBehavior::Pages(vec![page("S", "https://s.example.com/", "s")])],
        );
        let cache = QueryCache::new();
        let request = PluginWebSearchRequest {
            queries: vec!["q".to_string()],
            mode: Some("fast".to_string()),
            ..PluginWebSearchRequest::default()
        };
        execute_search(&config, &[short], &backend, &cache, request)
            .await
            .unwrap();
        assert_eq!(
            backend.search_calls()[0].timeout,
            Duration::from_secs(2)
        );
    }

    #[tokio::test]
    async fn fast_route_times_out_a_slow_source_and_falls_through() {
        let slow = source("demo:slow", "slow", 0);
        let fast = source("demo:fast", "fast", 1);
        let backend = MockBackend::new()
            .with_search(
                "demo:slow",
                vec![SearchBehavior::Delay(
                    Duration::from_secs(5),
                    vec![page("S", "https://slow.example.com/", "s")],
                )],
            )
            .with_search(
                "demo:fast",
                vec![SearchBehavior::Pages(vec![page("F", "https://fast.example.com/", "f")])],
            );
        let mut config = config();
        config.fast_timeout_secs = 1;
        let cache = QueryCache::new();
        let request = PluginWebSearchRequest {
            queries: vec!["q".to_string()],
            mode: Some("fast".to_string()),
            ..PluginWebSearchRequest::default()
        };
        let response = execute_search(&config, &[slow, fast], &backend, &cache, request)
            .await
            .unwrap();
        let query = &response.queries[0];
        assert_eq!(query.channels, vec!["demo:fast"]);
        assert!(query.errors[0].error.contains("timed out"));
    }

    #[tokio::test]
    async fn fast_route_triggers_fallback_only_after_primary_sources_fail() {
        let primary = source("demo:primary", "primary", 0);
        let backup = fallback(source("demo:backup", "backup", 1));
        let backend = MockBackend::new()
            .with_search("demo:primary", vec![SearchBehavior::Empty])
            .with_search(
                "demo:backup",
                vec![SearchBehavior::Pages(vec![page("B", "https://backup.example.com/", "backup")])],
            );
        let cache = QueryCache::new();
        let request = PluginWebSearchRequest {
            queries: vec!["q".to_string()],
            mode: Some("fast".to_string()),
            ..PluginWebSearchRequest::default()
        };
        let response = execute_search(&config(), &[primary, backup], &backend, &cache, request)
            .await
            .unwrap();
        let query = &response.queries[0];
        assert_eq!(query.channels, vec!["demo:backup"]);
        assert_eq!(query.results[0].sources, vec!["demo:backup"]);
        assert_eq!(
            backend
                .search_calls()
                .iter()
                .map(|call| call.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["demo:primary", "demo:backup"]
        );
    }

    // ---- balanced / full routing ------------------------------------------

    #[tokio::test]
    async fn balanced_route_runs_non_fallback_sources_concurrently_and_fuses() {
        let a = source("demo:a", "a", 0);
        let b = source("demo:b", "b", 1);
        let backup = fallback(source("demo:backup", "backup", 2));
        let backend = MockBackend::new()
            .with_search(
                "demo:a",
                vec![SearchBehavior::Pages(vec![
                    page("Shared A", "https://shared.example.com/", "short"),
                    page("Only A", "https://a.example.com/", "a"),
                ])],
            )
            .with_search(
                "demo:b",
                vec![SearchBehavior::Pages(vec![
                    page(
                        "Shared B (longer title)",
                        "https://www.shared.example.com",
                        "a much longer shared body",
                    ),
                    page("Only B", "https://b.example.com/", "b"),
                ])],
            )
            .with_search(
                "demo:backup",
                vec![SearchBehavior::Pages(vec![page("Backup", "https://backup.example.com/", "backup")])],
            );
        let cache = QueryCache::new();
        let response = execute_search(
            &config(),
            &[a, b, backup],
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let query = &response.queries[0];
        assert_eq!(query.channels.len(), 2);
        assert!(query.channels.contains(&"demo:a".to_string()));
        assert!(query.channels.contains(&"demo:b".to_string()));
        let shared = query
            .results
            .iter()
            .find(|hit| hit.url.contains("shared.example.com"))
            .unwrap();
        assert_eq!(shared.sources, vec!["demo:a", "demo:b"]);
        assert_eq!(shared.content, "a much longer shared body");
        assert_eq!(shared.title, "Shared B (longer title)");
        assert!((shared.score - (1.0 / 61.0 + 1.0 / 61.0)).abs() < 1e-9);
        // The fallback source is never called when the primary sources answered.
        assert!(backend
            .search_calls()
            .iter()
            .all(|call| call.source_key != "demo:backup"));
    }

    #[tokio::test]
    async fn balanced_route_triggers_fallback_only_when_all_primary_sources_fail_or_empty() {
        let error_source = source("demo:error", "error", 0);
        let empty_source = source("demo:empty", "empty", 1);
        let disabled = {
            let mut source = source("demo:disabled", "disabled", 2);
            source.enabled = false;
            source
        };
        let backup = fallback(source("demo:backup", "backup", 3));
        let backend = MockBackend::new()
            .with_search("demo:error", vec![SearchBehavior::Error("boom".to_string())])
            .with_search("demo:empty", vec![SearchBehavior::Empty])
            .with_search(
                "demo:backup",
                vec![SearchBehavior::Pages(vec![page("B", "https://backup.example.com/", "backup")])],
            );
        let cache = QueryCache::new();
        let response = execute_search(
            &config(),
            &[error_source, empty_source, disabled, backup],
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let query = &response.queries[0];
        assert_eq!(query.channels, vec!["demo:backup"]);
        assert_eq!(query.results.len(), 1);
        assert_eq!(query.errors.len(), 1);
        assert_eq!(query.errors[0].channel, "demo:error");
        let called: Vec<String> = backend
            .search_calls()
            .into_iter()
            .map(|call| call.source_key)
            .collect();
        assert!(!called.contains(&"demo:disabled".to_string()));
        assert!(called.contains(&"demo:backup".to_string()));
    }

    #[tokio::test]
    async fn source_modes_filter_participation() {
        let mut full_only = source("demo:full", "full", 0);
        full_only.modes = vec!["full".to_string()];
        let backend = MockBackend::new().with_search(
            "demo:full",
            vec![SearchBehavior::Pages(vec![page("F", "https://full.example.com/", "full")])],
        );
        let cache = QueryCache::new();

        let balanced = execute_search(
            &config(),
            std::slice::from_ref(&full_only),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(balanced.queries[0].results.is_empty());
        assert!(balanced.queries[0]
            .errors
            .iter()
            .any(|error| error.channel == "router"));
        assert!(backend.search_calls().is_empty());

        let full = execute_search(
            &config(),
            std::slice::from_ref(&full_only),
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                mode: Some("full".to_string()),
                no_cache: Some(true),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(full.mode, "full");
        assert_eq!(full.queries[0].results.len(), 1);
    }

    #[tokio::test]
    async fn explicit_channels_override_mode_and_match_source_key_or_search_id() {
        let a = source("demo:a", "alpha", 0);
        let b = source("demo:b", "beta", 1);
        let backup = fallback(source("demo:backup", "gamma", 2));
        let backend = MockBackend::new()
            .with_search("demo:a", vec![SearchBehavior::Error("should not run".to_string())])
            .with_search(
                "demo:b",
                vec![SearchBehavior::Pages(vec![page("B", "https://b.example.com/", "b")])],
            )
            .with_search(
                "demo:backup",
                vec![SearchBehavior::Pages(vec![page("G", "https://g.example.com/", "g")])],
            );
        let cache = QueryCache::new();

        // Explicit channels are called in parallel (not fast serial) and match by sourceKey or searchId.
        let response = execute_search(
            &config(),
            &[a, b, backup],
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                mode: Some("fast".to_string()),
                channels: Some(vec!["beta".to_string(), "demo:backup".to_string()]),
                limit: Some(50),
                no_cache: Some(true),
            },
        )
        .await
        .unwrap();
        let query = &response.queries[0];
        assert_eq!(query.channels.len(), 2);
        assert!(query.channels.contains(&"demo:b".to_string()));
        assert!(query.channels.contains(&"demo:backup".to_string()));
        let calls = backend.search_calls();
        assert!(calls.iter().all(|call| call.source_key != "demo:a"));
        assert_eq!(calls[0].limit, 50, "explicit channels keep the caller limit");
        assert_eq!(calls[0].timeout, Duration::from_secs(15));

        // Unknown channel names surface a router error without calling anything.
        let unknown_backend = MockBackend::new();
        let unknown = execute_search(
            &config(),
            &[source("demo:x", "x", 0)],
            &unknown_backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                channels: Some(vec!["nonexistent".to_string()]),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert!(unknown.queries[0].results.is_empty());
        assert_eq!(unknown.queries[0].errors[0].channel, "router");
    }

    #[tokio::test]
    async fn explicit_fallback_channel_is_not_called_twice_when_failing() {
        let backup = fallback(source("demo:backup", "backup", 0));
        let backend = MockBackend::new()
            .with_search("demo:backup", vec![SearchBehavior::Error("nope".to_string())]);
        let cache = QueryCache::new();
        let response = execute_search(
            &config(),
            &[backup],
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                channels: Some(vec!["backup".to_string()]),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(backend.search_calls().len(), 1);
        assert_eq!(response.queries[0].errors.len(), 1);
        assert_eq!(response.queries[0].errors[0].channel, "demo:backup");
    }

    #[tokio::test]
    async fn search_validates_mode_and_queries() {
        let backend = MockBackend::new();
        let cache = QueryCache::new();
        let invalid_mode = execute_search(
            &config(),
            &[],
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["q".to_string()],
                mode: Some("turbo".to_string()),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap_err();
        assert!(invalid_mode.contains("Invalid search mode"));

        let empty = execute_search(
            &config(),
            &[],
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: Vec::new(),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap_err();
        assert!(empty.contains("At least one"));

        let blank = execute_search(
            &config(),
            &[],
            &backend,
            &cache,
            search_request("   "),
        )
        .await
        .unwrap_err();
        assert!(blank.contains("blank"));

        let too_long = execute_search(
            &config(),
            &[],
            &backend,
            &cache,
            search_request(&"q".repeat(4_001)),
        )
        .await
        .unwrap_err();
        assert!(too_long.contains("4000"));
    }

    // ---- cache -------------------------------------------------------------

    #[tokio::test]
    async fn cache_hit_and_no_cache_bypass() {
        let a = source("demo:a", "a", 0);
        let backend = MockBackend::new().with_search(
            "demo:a",
            vec![SearchBehavior::Pages(vec![page("A", "https://a.example.com/", "a")])],
        );
        let cache = QueryCache::new();
        let config = config();

        let first = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(!first.queries[0].cached);
        assert!(first.queries[0].channel_elapsed_ms.contains_key("demo:a"));

        let second = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(second.queries[0].cached);
        assert_eq!(second.queries[0].elapsed_ms, 0);
        assert!(second.queries[0].channel_elapsed_ms.is_empty());
        assert_eq!(backend.search_calls().len(), 1);

        let forced = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                no_cache: Some(true),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert!(!forced.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 2);

        // noCache skips the read but still writes the fresh result back.
        let after_forced = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(after_forced.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 2);
    }

    #[tokio::test]
    async fn failed_or_empty_results_are_not_cached() {
        let failing = source("demo:fail", "fail", 0);
        let backend = MockBackend::new()
            .with_search("demo:fail", vec![SearchBehavior::Error("boom".to_string())]);
        let cache = QueryCache::new();
        let config = config();
        let first = execute_search(
            &config,
            std::slice::from_ref(&failing),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let second = execute_search(
            &config,
            std::slice::from_ref(&failing),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(first.queries[0].results.is_empty());
        assert!(!second.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 2);
        assert_eq!(cache.len(), 0);
    }

    #[tokio::test]
    async fn cache_can_be_disabled_and_is_keyed_by_limit_and_channels() {
        let a = source("demo:a", "a", 0);
        let backend = MockBackend::new()
            .with_search(
                "demo:a",
                vec![SearchBehavior::Pages(vec![page("A", "https://a.example.com/", "a")])],
            );
        let cache = QueryCache::new();
        let mut config = config();
        config.cache_enabled = false;
        let first = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let second = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(!first.queries[0].cached);
        assert!(!second.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 2);
        assert_eq!(cache.len(), 0);

        let mut enabled = config.clone();
        enabled.cache_enabled = true;
        execute_search(
            &enabled,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let with_limit = execute_search(
            &enabled,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                limit: Some(5),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert!(!with_limit.queries[0].cached, "a different limit misses the cache");
        let with_channels = execute_search(
            &enabled,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                channels: Some(vec!["a".to_string()]),
                limit: Some(20),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert!(
            !with_channels.queries[0].cached,
            "explicit channels use a different cache scope"
        );
    }

    #[tokio::test]
    async fn cache_entries_expire_and_can_be_cleared() {
        let a = source("demo:a", "a", 0);
        let backend = MockBackend::new().with_search(
            "demo:a",
            vec![SearchBehavior::Pages(vec![page("A", "https://a.example.com/", "a")])],
        );
        let cache = QueryCache::new();
        let mut config = config();
        config.cache_ttl_secs = 0;
        execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        let expired = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(!expired.queries[0].cached);

        config.cache_ttl_secs = 60;
        execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert_eq!(cache.clear(), 1);
        let after_clear = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(!after_clear.queries[0].cached);
    }

    #[tokio::test]
    async fn execute_search_runs_multiple_queries_concurrently_and_preserves_order() {
        let a = source("demo:a", "a", 0);
        let backend = MockBackend::new().with_search(
            "demo:a",
            vec![SearchBehavior::Delay(
                Duration::from_millis(300),
                vec![page("A", "https://a.example.com/", "a body")],
            )],
        );
        let cache = QueryCache::new();
        let config = config();
        let request = PluginWebSearchRequest {
            queries: vec!["first".to_string(), "second".to_string()],
            ..PluginWebSearchRequest::default()
        };

        let started = Instant::now();
        let response = execute_search(
            &config,
            std::slice::from_ref(&a),
            &backend,
            &cache,
            request.clone(),
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(550),
            "two 300ms queries must run concurrently, took {elapsed:?}"
        );
        assert_eq!(response.queries.len(), 2);
        assert_eq!(response.queries[0].query, "first");
        assert_eq!(response.queries[1].query, "second");
        assert!(response.queries.iter().all(|query| !query.cached));
        assert_eq!(backend.search_calls().len(), 2);

        // Both query results are cached independently and keep their order.
        let cached = execute_search(&config, &[a], &backend, &cache, request)
            .await
            .unwrap();
        assert!(cached.queries.iter().all(|query| query.cached));
        assert_eq!(cached.queries[0].query, "first");
        assert_eq!(cached.queries[1].query, "second");
        assert_eq!(backend.search_calls().len(), 2);
    }

    // ---- fetch -------------------------------------------------------------

    fn fetch_request(url: &str) -> PluginWebFetchRequest {
        PluginWebFetchRequest {
            urls: vec![url.to_string()],
            channels: None,
        }
    }

    #[tokio::test]
    async fn fetch_falls_back_when_content_is_too_short_or_the_source_errors() {
        let first = reader("demo:first", 0);
        let second = reader("demo:second", 1);

        // Short content (< 100 chars) downgrades to the next reader source.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("短".repeat(50))])
            .with_read("demo:second", vec![ReadBehavior::Content("长".repeat(150))]);
        let response = execute_fetch(
            &config(),
            &[first.clone(), second.clone()],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages.len(), 1);
        assert_eq!(response.pages[0].channel, "demo:second");
        assert_eq!(response.pages[0].content.chars().count(), 150);
        assert!(response.pages[0].error.is_none());
        assert_eq!(backend.read_calls().len(), 2);

        // An error on the first source also downgrades.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Error("extract failed".to_string())])
            .with_read("demo:second", vec![ReadBehavior::Content("好".repeat(100))]);
        let response = execute_fetch(
            &config(),
            &[first.clone(), second.clone()],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:second");
        assert_eq!(response.pages[0].content.chars().count(), 100);

        // Content at the threshold stops after the winning source.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("够".repeat(100))])
            .with_read("demo:second", vec![ReadBehavior::Content("后".repeat(500))]);
        let response = execute_fetch(
            &config(),
            &[first.clone(), second.clone()],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:first");
        assert_eq!(backend.read_calls().len(), 1);

        // When every source returns short content the longest one wins.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("a".repeat(10))])
            .with_read("demo:second", vec![ReadBehavior::Content("b".repeat(50))]);
        let response = execute_fetch(
            &config(),
            &[first.clone(), second.clone()],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:second");
        assert_eq!(response.pages[0].content.chars().count(), 50);

        // Every source failing yields a page-level error with the attempted errors.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Error("first error".to_string())])
            .with_read("demo:second", vec![ReadBehavior::Error("second error".to_string())]);
        let response = execute_fetch(
            &config(),
            &[first, second],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        let error = response.pages[0].error.as_deref().unwrap();
        assert!(error.contains("first error"));
        assert!(error.contains("second error"));
        assert!(response.pages[0].content.is_empty());
    }

    #[tokio::test]
    async fn fetch_uses_config_fetch_order_then_remaining_reading_sources() {
        let first = reader("demo:first", 0);
        let second = reader("demo:second", 1);
        let mut not_reader = source("demo:not-reader", "nr", 2);
        not_reader.reads = false;
        let mut disabled_reader = reader("demo:disabled", 3);
        disabled_reader.enabled = false;
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("一".repeat(500))])
            .with_read("demo:second", vec![ReadBehavior::Content("二".repeat(500))]);
        let mut config = config();
        config.fetch_order = vec!["second".to_string()];

        let response = execute_fetch(
            &config,
            &[first.clone(), second.clone(), not_reader.clone(), disabled_reader],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:second");
        let calls = backend.read_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].source_key, "demo:second");
        assert_eq!(calls[0].url, "https://example.com/page");
        assert_eq!(calls[0].timeout, Duration::from_secs(15));

        // An unnamed reader source is appended after the listed ones.
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("a".repeat(10))])
            .with_read("demo:second", vec![ReadBehavior::Content("b".repeat(500))]);
        let config = PluginSearchConfig {
            fetch_order: vec!["demo:first".to_string()],
            ..PluginSearchConfig::default()
        };
        let response = execute_fetch(
            &config,
            &[first, second, not_reader],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:second");
        assert_eq!(
            backend
                .read_calls()
                .iter()
                .map(|call| call.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["demo:first", "demo:second"]
        );

        // Explicit channels respect the caller's order.
        let first = reader("demo:first", 0);
        let second = reader("demo:second", 1);
        let backend = MockBackend::new()
            .with_read("demo:first", vec![ReadBehavior::Content("a".repeat(500))])
            .with_read("demo:second", vec![ReadBehavior::Content("b".repeat(500))]);
        let response = execute_fetch(
            &config,
            &[first, second],
            &backend,
            PluginWebFetchRequest {
                urls: vec!["https://example.com/page".to_string()],
                channels: Some(vec!["first".to_string(), "second".to_string()]),
            },
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:first");
        assert_eq!(backend.read_calls().len(), 1);
    }

    #[tokio::test]
    async fn fetch_validates_urls_and_count_and_handles_no_reader_sources() {
        let backend = MockBackend::new();
        let cache_unused = reader("demo:reader", 0);
        for url in ["ftp://example.com/a", "file:///etc/passwd", "javascript:alert(1)", "not a url"] {
            let error = execute_fetch(&config(), &[cache_unused.clone()], &backend, fetch_request(url))
                .await
                .unwrap_err();
            assert!(error.contains("Unsupported URL") || error.contains("Invalid URL"), "{error}");
        }
        let too_many = execute_fetch(
            &config(),
            &[cache_unused.clone()],
            &backend,
            PluginWebFetchRequest {
                urls: (0..11).map(|index| format!("https://example.com/{index}")).collect(),
                channels: None,
            },
        )
        .await
        .unwrap_err();
        assert!(too_many.contains("At most 10 URLs"));

        let empty = execute_fetch(
            &config(),
            &[cache_unused],
            &backend,
            PluginWebFetchRequest {
                urls: Vec::new(),
                channels: None,
            },
        )
        .await
        .unwrap_err();
        assert!(empty.contains("At least one URL"));

        // No enabled reader source produces a page-level error instead of a hard failure.
        let no_readers = source("demo:search", "search", 0);
        let response = execute_fetch(
            &config(),
            &[no_readers],
            &backend,
            fetch_request("https://example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages.len(), 1);
        assert!(response.pages[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("No enabled sources support reading pages"));
    }

    #[tokio::test]
    async fn fetch_blocks_non_public_literal_urls_before_calling_readers() {
        let reader_source = reader("demo:reader", 0);
        let backend = MockBackend::new()
            .with_read("demo:reader", vec![ReadBehavior::Content("x".repeat(200))]);

        for url in [
            "http://127.0.0.1/secret",
            "http://10.0.0.1/secret",
            "http://192.168.1.1/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/secret",
            "http://192.0.0.1/secret",
            "http://198.18.0.1/secret",
            "http://240.0.0.1/secret",
            "http://[::1]/secret",
            "http://[::ffff:127.0.0.1]/secret",
            "http://[64:ff9b::127.0.0.1]/secret",
            "http://[fd00::1]/secret",
            "http://[fe80::1]/secret",
            "http://[2001:db8::1]/secret",
            "http://localhost/secret",
            "http://service.internal/secret",
            "http://printer.local/secret",
            "http://router.home.arpa/secret",
            "https://user:pass@example.com/secret",
        ] {
            let error = execute_fetch(
                &config(),
                std::slice::from_ref(&reader_source),
                &backend,
                fetch_request(url),
            )
            .await
            .unwrap_err();
            assert!(!error.is_empty(), "{url} should be rejected");
        }
        assert!(backend.read_calls().is_empty());
        assert!(
            backend.resolve_calls().is_empty(),
            "blocked literal URLs never reach DNS resolution"
        );

        // A public IP literal is accepted and skips DNS resolution.
        let response = execute_fetch(
            &config(),
            std::slice::from_ref(&reader_source),
            &backend,
            fetch_request("http://93.184.216.34/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:reader");
        assert!(response.pages[0].error.is_none());
        assert!(backend.resolve_calls().is_empty());
        assert_eq!(backend.read_calls().len(), 1);
    }

    #[tokio::test]
    async fn fetch_rejects_hosts_resolving_to_private_mixed_empty_or_failed_dns() {
        let reader_source = reader("demo:reader", 0);
        let public = public_test_ip();
        let cases: Vec<(&str, ResolveBehavior, &str)> = vec![
            (
                "https://127.0.0.1.nip.io/secret",
                ResolveBehavior::Addresses(vec![IpAddr::from([127, 0, 0, 1])]),
                "non-public",
            ),
            (
                "https://mixed.example.com/secret",
                ResolveBehavior::Addresses(vec![public, IpAddr::from([10, 0, 0, 1])]),
                "non-public",
            ),
            (
                "https://empty.example.com/secret",
                ResolveBehavior::Empty,
                "did not resolve",
            ),
            (
                "https://broken.example.com/secret",
                ResolveBehavior::Error("dns failure".to_string()),
                "dns failure",
            ),
            (
                "https://slow.example.com/secret",
                ResolveBehavior::Timeout(Duration::from_millis(5)),
                "timed out",
            ),
        ];

        for (url, behavior, expected) in cases {
            let host = url::Url::parse(url)
                .unwrap()
                .host_str()
                .unwrap()
                .to_string();
            let backend = MockBackend::new()
                .with_read("demo:reader", vec![ReadBehavior::Content("x".repeat(200))])
                .with_resolve(&host, behavior);
            let error = execute_fetch(
                &config(),
                std::slice::from_ref(&reader_source),
                &backend,
                fetch_request(url),
            )
            .await
            .unwrap_err();
            assert!(
                error.contains(expected),
                "{url}: expected error containing {expected:?}, got {error:?}"
            );
            assert!(
                backend.read_calls().is_empty(),
                "{url} must not reach read hooks"
            );
        }

        // Every resolved address public: the fetch proceeds.
        let backend = MockBackend::new()
            .with_read("demo:reader", vec![ReadBehavior::Content("x".repeat(200))])
            .with_resolve(
                "public.example.com",
                ResolveBehavior::Addresses(vec![public, IpAddr::from([1, 1, 1, 1])]),
            );
        let response = execute_fetch(
            &config(),
            std::slice::from_ref(&reader_source),
            &backend,
            fetch_request("https://public.example.com/page"),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:reader");
        assert!(response.pages[0].error.is_none());
        assert_eq!(
            backend.resolve_calls(),
            vec![("public.example.com".to_string(), 443)]
        );
    }

    #[tokio::test]
    async fn fetch_resolves_multiple_hosts_concurrently_and_passes_the_port() {
        let reader_source = reader("demo:reader", 0);
        let backend = MockBackend::new()
            .with_read(
                "demo:reader",
                vec![ReadBehavior::EchoLong("page".to_string())],
            )
            .with_resolve(
                "one.example.com",
                ResolveBehavior::Delay(Duration::from_millis(250), vec![public_test_ip()]),
            )
            .with_resolve(
                "two.example.com",
                ResolveBehavior::Delay(Duration::from_millis(250), vec![public_test_ip()]),
            );

        let started = Instant::now();
        let response = execute_fetch(
            &config(),
            &[reader_source],
            &backend,
            PluginWebFetchRequest {
                urls: vec![
                    "https://one.example.com/a".to_string(),
                    "http://two.example.com:8080/b".to_string(),
                ],
                channels: None,
            },
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(450),
            "both host lookups must run concurrently, took {elapsed:?}"
        );
        assert_eq!(response.pages.len(), 2);
        let mut resolve_calls = backend.resolve_calls();
        resolve_calls.sort();
        assert_eq!(
            resolve_calls,
            vec![
                ("one.example.com".to_string(), 443),
                ("two.example.com".to_string(), 8080),
            ]
        );
        assert_eq!(backend.read_calls().len(), 2);
    }

    #[tokio::test]
    async fn default_resolve_host_returns_literal_addresses() {
        let addresses = DefaultResolveBackend
            .resolve_host("93.184.216.34", 443)
            .await
            .unwrap();
        assert!(addresses.contains(&public_test_ip()));
    }

    #[tokio::test]
    async fn fetch_runs_multiple_urls_in_parallel_and_preserves_order() {
        let reader_source = reader("demo:reader", 0);
        let backend = MockBackend::new()
            .with_read("demo:reader", vec![ReadBehavior::EchoLong("content".to_string())]);
        let urls = vec![
            "https://example.com/one".to_string(),
            "https://example.com/two".to_string(),
            "https://example.com/three".to_string(),
        ];
        let response = execute_fetch(
            &config(),
            &[reader_source],
            &backend,
            PluginWebFetchRequest {
                urls: urls.clone(),
                channels: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(response.pages.len(), 3);
        for (page, url) in response.pages.iter().zip(urls.iter()) {
            assert_eq!(&page.url, url);
            assert!(page.content.contains(url));
            assert_eq!(page.channel, "demo:reader");
            assert!(page.content.chars().count() >= MIN_FETCH_CONTENT_CHARS);
            assert!(page.error.is_none());
        }
    }

    #[test]
    fn fetch_candidates_follow_fetch_order_matches_search_id_and_appends_rest() {
        let first = reader("demo:first", 0);
        let mut second = reader("demo:second", 1);
        second.search_id = "second-id".to_string();
        let mut disabled = reader("demo:disabled", 2);
        disabled.enabled = false;
        let config = PluginSearchConfig {
            fetch_order: vec!["second-id".to_string(), "unknown".to_string()],
            ..PluginSearchConfig::default()
        };
        let candidates = fetch_candidates(&config, &[first.clone(), second.clone(), disabled], None);
        assert_eq!(
            candidates
                .iter()
                .map(|source| source.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["demo:second", "demo:first"]
        );
    }

    #[test]
    fn source_config_defaults_match_discovery_defaults() {
        let config_source = PluginSearchSourceConfig::default();
        let source = source("demo:a", "a", 0);
        assert_eq!(config_source.enabled, source.enabled);
        assert_eq!(config_source.fallback_only, source.fallback_only);
        assert_eq!(config_source.timeout_secs, source.timeout_secs);
        assert_eq!(config_source.modes, source.modes);
    }

    #[tokio::test]
    async fn read_only_sources_never_participate_in_web_search() {
        let mut read_only = reader("builtin:search-x:github", 0);
        read_only.searches = false;
        read_only.read_priority = true;
        let searchable = source("demo:web", "web", 1);
        let backend = MockBackend::new().with_search(
            "demo:web",
            vec![SearchBehavior::Pages(vec![page(
                "Title",
                "https://example.com/result",
                "body",
            )])],
        );

        // Explicit channels naming only the read-only source never call it.
        let response = execute_search(
            &config(),
            &[read_only.clone(), searchable.clone()],
            &backend,
            &QueryCache::new(),
            PluginWebSearchRequest {
                queries: vec!["rust".to_string()],
                channels: Some(vec!["github".to_string()]),
                ..PluginWebSearchRequest::default()
            },
        )
        .await
        .unwrap();
        assert!(response.queries[0].results.is_empty());
        assert!(response.queries[0]
            .errors
            .iter()
            .any(|error| error.error.contains("No enabled search sources match")));
        assert!(backend.search_calls().is_empty());

        // Parallel modes only dispatch to sources with an execute hook.
        let response = execute_search(
            &config(),
            &[read_only.clone(), searchable],
            &backend,
            &QueryCache::new(),
            search_request("rust"),
        )
        .await
        .unwrap();
        assert_eq!(response.queries[0].channels, vec!["demo:web"]);
        let calls = backend.search_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].source_key, "demo:web");

        // A read-only fallback source is still excluded from search.
        read_only.fallback_only = true;
        let backend = MockBackend::new();
        let response = execute_search(
            &config(),
            &[read_only],
            &backend,
            &QueryCache::new(),
            search_request("rust"),
        )
        .await
        .unwrap();
        assert!(response.queries[0].results.is_empty());
        assert!(backend.search_calls().is_empty());
        assert!(response.queries[0]
            .errors
            .iter()
            .any(|error| error.error.contains("No enabled search sources")));
    }

    #[tokio::test]
    async fn read_priority_readers_go_first_and_skip_unsupported_urls_silently() {
        let mut priority = reader("builtin:search-x:github", 5);
        priority.searches = false;
        priority.read_priority = true;
        let normal = reader("demo:web", 0);
        let base_config = config();

        let candidates = fetch_candidates(&base_config, &[normal.clone(), priority.clone()], None);
        assert_eq!(
            candidates
                .iter()
                .map(|source| source.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["builtin:search-x:github", "demo:web"]
        );

        // A priority reader that is not listed in fetchOrder still goes first.
        let ordered = PluginSearchConfig {
            fetch_order: vec!["demo:web".to_string()],
            ..PluginSearchConfig::default()
        };
        let candidates = fetch_candidates(&ordered, &[normal.clone(), priority.clone()], None);
        assert_eq!(
            candidates
                .iter()
                .map(|source| source.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["builtin:search-x:github", "demo:web"]
        );

        // An explicitly listed priority reader respects its explicit position.
        let explicit_after = PluginSearchConfig {
            fetch_order: vec!["demo:web".to_string(), "builtin:search-x:github".to_string()],
            ..PluginSearchConfig::default()
        };
        let candidates =
            fetch_candidates(&explicit_after, &[normal.clone(), priority.clone()], None);
        assert_eq!(
            candidates
                .iter()
                .map(|source| source.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["demo:web", "builtin:search-x:github"]
        );
        let explicit_before = PluginSearchConfig {
            fetch_order: vec!["builtin:search-x:github".to_string(), "demo:web".to_string()],
            ..PluginSearchConfig::default()
        };
        let candidates =
            fetch_candidates(&explicit_before, &[normal.clone(), priority.clone()], None);
        assert_eq!(
            candidates
                .iter()
                .map(|source| source.source_key.as_str())
                .collect::<Vec<_>>(),
            vec!["builtin:search-x:github", "demo:web"]
        );

        // `unsupported:` from a priority source falls through to the next reader.
        let backend = MockBackend::new()
            .with_read(
                "builtin:search-x:github",
                vec![ReadBehavior::Error(
                    "unsupported: not a GitHub issue/PR/release URL".to_string(),
                )],
            )
            .with_read(
                "demo:web",
                vec![ReadBehavior::EchoLong("page".to_string())],
            );
        let response = execute_fetch(
            &base_config,
            &[normal.clone(), priority.clone()],
            &backend,
            fetch_request("https://example.com/post"),
        )
        .await
        .unwrap();
        let page = &response.pages[0];
        assert_eq!(page.channel, "demo:web");
        assert!(page.error.is_none());
        assert!(page.content.contains("https://example.com/post"));

        // Ordinary errors still surface; silently skipped unsupported ones do not.
        let backend = MockBackend::new()
            .with_read(
                "builtin:search-x:github",
                vec![ReadBehavior::Error(
                    "unsupported: not a GitHub issue/PR/release URL".to_string(),
                )],
            )
            .with_read(
                "demo:web",
                vec![ReadBehavior::Error("extract failed".to_string())],
            );
        let response = execute_fetch(
            &base_config,
            &[normal, priority.clone()],
            &backend,
            fetch_request("https://example.com/post"),
        )
        .await
        .unwrap();
        let error = response.pages[0].error.as_deref().unwrap();
        assert!(error.contains("extract failed"), "{error}");
        assert!(!error.contains("unsupported"), "{error}");

        // When every reader failed, the priority source's error is reported.
        let backend = MockBackend::new().with_read(
            "builtin:search-x:github",
            vec![ReadBehavior::Error(
                "unsupported: not a GitHub issue/PR/release URL".to_string(),
            )],
        );
        let response = execute_fetch(
            &base_config,
            &[priority],
            &backend,
            fetch_request("https://example.com/post"),
        )
        .await
        .unwrap();
        let error = response.pages[0].error.as_deref().unwrap();
        assert!(error.contains("unsupported: not a GitHub issue/PR/release URL"));
    }
}
