//! Data contracts shared by the plugin web search / page read hub.
//!
//! Every DTO is camelCase so the same shape crosses the Tauri IPC boundary and
//! the headless JSON-RPC dispatcher without a translation layer. The config
//! mirrors the `search-x` defaults: three routing modes, a bounded query cache
//! and a smaller MCP output budget.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// The three routing modes shared by the router and each source.
pub const SEARCH_MODES: [&str; 3] = ["fast", "balanced", "full"];
pub const MODE_FAST: &str = "fast";
pub const MODE_BALANCED: &str = "balanced";
pub const MODE_FULL: &str = "full";

/// A source nobody configured yet runs with these defaults.
pub const DEFAULT_SOURCE_TIMEOUT_SECS: u64 = 15;
pub const MAX_SOURCE_TIMEOUT_SECS: u64 = 120;
pub const MAX_SOURCE_ORDER: usize = 100_000;
pub const MAX_SOURCE_MODES: usize = SEARCH_MODES.len();

/// Every mode enabled for a freshly discovered source.
pub fn all_search_modes() -> Vec<String> {
    SEARCH_MODES.iter().map(|mode| mode.to_string()).collect()
}

fn default_true() -> bool {
    true
}

// ---- persisted config -------------------------------------------------------

/// Per-source overrides persisted in `PluginSettings.search_config.sources`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchSourceConfig {
    pub source_key: String,
    pub enabled: bool,
    pub fallback_only: bool,
    pub order: usize,
    pub timeout_secs: u64,
    pub modes: Vec<String>,
}

impl Default for PluginSearchSourceConfig {
    fn default() -> Self {
        Self {
            source_key: String::new(),
            enabled: true,
            fallback_only: false,
            order: 0,
            timeout_secs: DEFAULT_SOURCE_TIMEOUT_SECS,
            modes: all_search_modes(),
        }
    }
}

/// Global aggregation, cache and MCP output budget settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchConfig {
    pub default_mode: String,
    pub default_limit: usize,
    pub fast_limit: usize,
    pub fast_timeout_secs: u64,
    pub cache_enabled: bool,
    pub cache_ttl_secs: u64,
    pub cache_max_entries: usize,
    pub mcp_max_response_chars: usize,
    pub mcp_max_content_chars: usize,
    pub mcp_max_fetch_content_chars: usize,
    pub mcp_max_queries: usize,
    pub mcp_default_limit: usize,
    pub fetch_order: Vec<String>,
    pub sources: Vec<PluginSearchSourceConfig>,
}

impl Default for PluginSearchConfig {
    fn default() -> Self {
        Self {
            default_mode: MODE_BALANCED.to_string(),
            default_limit: 20,
            fast_limit: 10,
            fast_timeout_secs: 5,
            cache_enabled: true,
            cache_ttl_secs: 300,
            cache_max_entries: 500,
            mcp_max_response_chars: 50_000,
            mcp_max_content_chars: 1_500,
            mcp_max_fetch_content_chars: 10_000,
            mcp_max_queries: 3,
            mcp_default_limit: 8,
            fetch_order: Vec::new(),
            sources: Vec::new(),
        }
    }
}

/// Validate and normalize a config submitted by the UI / RPC caller.
///
/// Wrong enum values, malformed or duplicate source keys are rejected; numeric
/// limits are clamped into their documented ranges so a stale or hostile
/// payload can never wedge the router, cache or MCP budget.
pub fn normalize_search_config(config: &PluginSearchConfig) -> Result<PluginSearchConfig, String> {
    let default_mode = config.default_mode.trim().to_ascii_lowercase();
    if !SEARCH_MODES.contains(&default_mode.as_str()) {
        return Err(format!(
            "Invalid defaultMode '{}': expected fast, balanced or full",
            config.default_mode
        ));
    }

    let mut fetch_order = Vec::new();
    let mut seen_fetch_order = HashSet::new();
    for raw in &config.fetch_order {
        let name = raw.trim();
        if !name.is_empty() && seen_fetch_order.insert(name.to_string()) {
            fetch_order.push(name.to_string());
        }
    }

    let mut seen_sources = HashSet::new();
    let mut sources = Vec::with_capacity(config.sources.len());
    for source in &config.sources {
        let source_key = source.source_key.trim();
        let valid_key = source_key.split_once(':').is_some_and(|(plugin_id, search_id)| {
            !plugin_id.trim().is_empty() && !search_id.trim().is_empty()
        });
        if !valid_key {
            return Err(format!(
                "Invalid sourceKey '{}': expected <pluginId>:<searchId>",
                source.source_key
            ));
        }
        if !seen_sources.insert(source_key.to_string()) {
            return Err(format!("Duplicate sourceKey '{source_key}'"));
        }
        let mut modes: Vec<String> = Vec::new();
        for raw_mode in &source.modes {
            let mode = raw_mode.trim().to_ascii_lowercase();
            if !SEARCH_MODES.contains(&mode.as_str()) {
                return Err(format!(
                    "Invalid mode '{}' for source '{source_key}': expected fast, balanced or full",
                    raw_mode
                ));
            }
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        sources.push(PluginSearchSourceConfig {
            source_key: source_key.to_string(),
            enabled: source.enabled,
            fallback_only: source.fallback_only,
            order: source.order.min(MAX_SOURCE_ORDER),
            timeout_secs: source
                .timeout_secs
                .clamp(1, MAX_SOURCE_TIMEOUT_SECS),
            modes,
        });
    }

    Ok(PluginSearchConfig {
        default_mode,
        default_limit: config.default_limit.clamp(1, 100),
        fast_limit: config.fast_limit.clamp(1, 100),
        fast_timeout_secs: config.fast_timeout_secs.clamp(1, 60),
        cache_enabled: config.cache_enabled,
        cache_ttl_secs: config.cache_ttl_secs.clamp(0, 86_400),
        cache_max_entries: config.cache_max_entries.clamp(1, 10_000),
        mcp_max_response_chars: config.mcp_max_response_chars.clamp(1_000, 500_000),
        mcp_max_content_chars: config.mcp_max_content_chars.clamp(100, 100_000),
        mcp_max_fetch_content_chars: config.mcp_max_fetch_content_chars.clamp(100, 100_000),
        mcp_max_queries: config.mcp_max_queries.clamp(1, 10),
        mcp_default_limit: config.mcp_default_limit.clamp(1, 100),
        fetch_order,
        sources,
    })
}

// ---- listing views ----------------------------------------------------------

/// One search/read source discovered from an installed plugin's hooks, merged
/// with its persisted override.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSearchSourceView {
    pub source_key: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub search_id: String,
    pub name: String,
    pub description: String,
    pub reads: bool,
    /// Whether the source exports an `execute` hook; read-only sources (such
    /// as GitHub's issue/PR/release reader) are false and never searched.
    #[serde(default = "default_true")]
    pub searches: bool,
    /// Whether this reader runs before ordinary readers for page fetches.
    #[serde(default)]
    pub read_priority: bool,
    pub key_optional: bool,
    /// `key: false` in the hook: the API takes no key at all, so the UI hides
    /// the key (and URL) fields. It is treated as keyless like `keyOptional`.
    #[serde(default)]
    pub no_key: bool,
    pub need_url: bool,
    pub keys_url: String,
    pub provider_id: String,
    pub enabled: bool,
    pub fallback_only: bool,
    pub order: usize,
    pub timeout_secs: u64,
    pub modes: Vec<String>,
}

/// Live listing the Tools Center shows in the web search tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSearchListingView {
    pub sources: Vec<PluginSearchSourceView>,
    pub cache_entries: usize,
    pub endpoint_url: String,
    pub gateway_running: bool,
    pub mcp_server_id: String,
    pub mcp_synced: bool,
}

/// Result of `plugins_clear_search_cache`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSearchCacheClearResult {
    pub cleared: usize,
}

// ---- search requests / responses -------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginWebSearchRequest {
    pub queries: Vec<String>,
    pub mode: Option<String>,
    pub channels: Option<Vec<String>>,
    pub limit: Option<usize>,
    pub no_cache: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebSearchHit {
    pub title: String,
    pub url: String,
    pub content: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebSearchError {
    pub channel: String,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebSearchQueryResult {
    pub query: String,
    pub results: Vec<PluginWebSearchHit>,
    pub channels: Vec<String>,
    pub channel_elapsed_ms: std::collections::HashMap<String, u64>,
    pub cached: bool,
    pub elapsed_ms: u64,
    pub errors: Vec<PluginWebSearchError>,
    pub truncated: bool,
    pub omitted_results: usize,
}

impl Default for PluginWebSearchQueryResult {
    fn default() -> Self {
        Self {
            query: String::new(),
            results: Vec::new(),
            channels: Vec::new(),
            channel_elapsed_ms: std::collections::HashMap::new(),
            cached: false,
            elapsed_ms: 0,
            errors: Vec::new(),
            truncated: false,
            omitted_results: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebSearchResponse {
    pub mode: String,
    pub queries: Vec<PluginWebSearchQueryResult>,
    pub elapsed_ms: u64,
}

// ---- fetch requests / responses --------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginWebFetchRequest {
    pub urls: Vec<String>,
    pub channels: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebFetchPage {
    pub url: String,
    pub title: String,
    pub content: String,
    pub channel: String,
    pub elapsed_ms: u64,
    pub truncated: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginWebFetchResponse {
    pub pages: Vec<PluginWebFetchPage>,
    pub elapsed_ms: u64,
    pub truncated: bool,
    pub omitted_pages: usize,
}

// ---- internal source and backend shapes -------------------------------------

/// A discovered search source merged with the user's per-source config. The
/// router only ever sees this resolved view.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchSource {
    /// Package spec the Bun host knows the plugin by.
    pub plugin_spec: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub search_id: String,
    pub name: String,
    pub description: String,
    pub reads: bool,
    /// Whether the source exports an `execute` hook; read-only sources never
    /// take part in web search.
    pub searches: bool,
    /// Whether this reader runs before ordinary readers for page fetches.
    pub read_priority: bool,
    pub key_optional: bool,
    /// Whether the API takes no key at all (`key: false`); it shares
    /// `key_optional`'s ready-without-a-key semantics and is kept separately
    /// so the UI can hide the key and URL fields.
    pub no_key: bool,
    pub need_url: bool,
    pub keys_url: String,
    pub provider_id: String,
    pub source_key: String,
    pub enabled: bool,
    pub fallback_only: bool,
    pub order: usize,
    pub timeout_secs: u64,
    pub modes: Vec<String>,
}

impl SearchSource {
    pub fn modes_contains(&self, mode: &str) -> bool {
        self.modes.iter().any(|candidate| candidate == mode)
    }

    pub fn matches_name(&self, name: &str) -> bool {
        self.source_key == name || self.search_id == name
    }
}

impl From<&SearchSource> for PluginSearchSourceView {
    fn from(source: &SearchSource) -> Self {
        Self {
            source_key: source.source_key.clone(),
            plugin_id: source.plugin_id.clone(),
            plugin_name: source.plugin_name.clone(),
            search_id: source.search_id.clone(),
            name: source.name.clone(),
            description: source.description.clone(),
            reads: source.reads,
            searches: source.searches,
            read_priority: source.read_priority,
            key_optional: source.key_optional,
            no_key: source.no_key,
            need_url: source.need_url,
            keys_url: source.keys_url.clone(),
            provider_id: source.provider_id.clone(),
            enabled: source.enabled,
            fallback_only: source.fallback_only,
            order: source.order,
            timeout_secs: source.timeout_secs,
            modes: source.modes.clone(),
        }
    }
}

/// One page a plugin's search hook returned, before URL cleanup and merging.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchPage {
    pub title: String,
    pub url: String,
    pub content: String,
    pub published_at: Option<String>,
}

/// One page a plugin's read hook returned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadPage {
    pub title: String,
    pub url: String,
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(source_key: &str) -> PluginSearchSourceConfig {
        PluginSearchSourceConfig {
            source_key: source_key.to_string(),
            ..PluginSearchSourceConfig::default()
        }
    }

    #[test]
    fn defaults_match_the_search_x_contract() {
        let config = PluginSearchConfig::default();
        assert_eq!(config.default_mode, "balanced");
        assert_eq!(config.default_limit, 20);
        assert_eq!(config.fast_limit, 10);
        assert_eq!(config.fast_timeout_secs, 5);
        assert!(config.cache_enabled);
        assert_eq!(config.cache_ttl_secs, 300);
        assert_eq!(config.cache_max_entries, 500);
        assert_eq!(config.mcp_max_response_chars, 50_000);
        assert_eq!(config.mcp_max_content_chars, 1_500);
        assert_eq!(config.mcp_max_fetch_content_chars, 10_000);
        assert_eq!(config.mcp_max_queries, 3);
        assert_eq!(config.mcp_default_limit, 8);
        assert!(config.fetch_order.is_empty());
        assert!(config.sources.is_empty());

        let source = PluginSearchSourceConfig::default();
        assert!(source.enabled);
        assert!(!source.fallback_only);
        assert_eq!(source.timeout_secs, 15);
        assert_eq!(source.modes, vec!["fast", "balanced", "full"]);
    }

    #[test]
    fn empty_json_deserializes_to_defaults() {
        let config: PluginSearchConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(config, PluginSearchConfig::default());
        let source: PluginSearchSourceConfig =
            serde_json::from_value(serde_json::json!({"sourceKey": "demo:search"})).unwrap();
        assert!(source.enabled);
        assert_eq!(source.timeout_secs, 15);
        assert_eq!(source.modes, vec!["fast", "balanced", "full"]);
    }

    #[test]
    fn normalize_clamps_numbers_and_cleans_lists() {
        let config = PluginSearchConfig {
            default_mode: " Full ".to_string(),
            default_limit: 0,
            fast_limit: 500,
            fast_timeout_secs: 0,
            cache_enabled: true,
            cache_ttl_secs: 999_999,
            cache_max_entries: 0,
            mcp_max_response_chars: 10,
            mcp_max_content_chars: 1,
            mcp_max_fetch_content_chars: 999_999,
            mcp_max_queries: 0,
            mcp_default_limit: 500,
            fetch_order: vec![
                " b ".to_string(),
                "".to_string(),
                "a".to_string(),
                "b".to_string(),
            ],
            sources: vec![PluginSearchSourceConfig {
                source_key: " demo:search ".to_string(),
                enabled: true,
                fallback_only: true,
                order: usize::MAX,
                timeout_secs: 0,
                modes: vec![
                    "FAST".to_string(),
                    "fast".to_string(),
                    "balanced".to_string(),
                ],
            }],
        };

        let normalized = normalize_search_config(&config).unwrap();
        assert_eq!(normalized.default_mode, "full");
        assert_eq!(normalized.default_limit, 1);
        assert_eq!(normalized.fast_limit, 100);
        assert_eq!(normalized.fast_timeout_secs, 1);
        assert_eq!(normalized.cache_ttl_secs, 86_400);
        assert_eq!(normalized.cache_max_entries, 1);
        assert_eq!(normalized.mcp_max_response_chars, 1_000);
        assert_eq!(normalized.mcp_max_content_chars, 100);
        assert_eq!(normalized.mcp_max_fetch_content_chars, 100_000);
        assert_eq!(normalized.mcp_max_queries, 1);
        assert_eq!(normalized.mcp_default_limit, 100);
        assert_eq!(normalized.fetch_order, vec!["b", "a"]);
        assert_eq!(normalized.sources[0].source_key, "demo:search");
        assert_eq!(normalized.sources[0].order, MAX_SOURCE_ORDER);
        assert_eq!(normalized.sources[0].timeout_secs, 1);
        assert_eq!(normalized.sources[0].modes, vec!["fast", "balanced"]);
    }

    #[test]
    fn normalize_rejects_bad_modes_and_source_keys() {
        let bad_mode = PluginSearchConfig {
            default_mode: "turbo".to_string(),
            ..PluginSearchConfig::default()
        };
        assert!(normalize_search_config(&bad_mode)
            .unwrap_err()
            .contains("Invalid defaultMode"));

        let bad_source_mode = PluginSearchConfig {
            sources: vec![PluginSearchSourceConfig {
                modes: vec!["fast".to_string(), "warp".to_string()],
                ..source("demo:search")
            }],
            ..PluginSearchConfig::default()
        };
        assert!(normalize_search_config(&bad_source_mode)
            .unwrap_err()
            .contains("Invalid mode 'warp'"));

        let bad_key = PluginSearchConfig {
            sources: vec![source("no-colon")],
            ..PluginSearchConfig::default()
        };
        assert!(normalize_search_config(&bad_key)
            .unwrap_err()
            .contains("Invalid sourceKey"));

        let empty_part = PluginSearchConfig {
            sources: vec![source("demo:")],
            ..PluginSearchConfig::default()
        };
        assert!(normalize_search_config(&empty_part)
            .unwrap_err()
            .contains("Invalid sourceKey"));

        let duplicate = PluginSearchConfig {
            sources: vec![source("demo:search"), source("demo:search")],
            ..PluginSearchConfig::default()
        };
        assert!(normalize_search_config(&duplicate)
            .unwrap_err()
            .contains("Duplicate sourceKey"));
    }

    #[test]
    fn source_view_uses_camel_case_and_keeps_optional_strings_present() {
        let source = SearchSource {
            plugin_spec: "@scope/demo".to_string(),
            plugin_id: "demo-id".to_string(),
            plugin_name: "Demo".to_string(),
            search_id: "web".to_string(),
            name: "Demo Web".to_string(),
            description: String::new(),
            reads: true,
            searches: false,
            read_priority: true,
            key_optional: false,
            no_key: true,
            need_url: true,
            keys_url: String::new(),
            provider_id: String::new(),
            source_key: "demo-id:web".to_string(),
            enabled: true,
            fallback_only: false,
            order: 2,
            timeout_secs: 15,
            modes: all_search_modes(),
        };
        let value = serde_json::to_value(PluginSearchSourceView::from(&source)).unwrap();
        assert_eq!(value["sourceKey"], "demo-id:web");
        assert_eq!(value["pluginId"], "demo-id");
        assert_eq!(value["searchId"], "web");
        assert_eq!(value["keysUrl"], "");
        assert_eq!(value["providerId"], "");
        assert_eq!(value["noKey"], true);
        assert_eq!(value["needUrl"], true);
        assert_eq!(value["reads"], true);
        assert_eq!(value["searches"], false);
        assert_eq!(value["readPriority"], true);
        assert_eq!(value["timeoutSecs"], 15);
        assert_eq!(value["modes"], serde_json::json!(["fast", "balanced", "full"]));
        assert!(value.get("source_key").is_none());
    }

    #[test]
    fn source_view_deserializes_older_payloads_with_searches_enabled() {
        let view: PluginSearchSourceView = serde_json::from_value(serde_json::json!({
            "sourceKey": "demo:web",
            "pluginId": "demo",
            "pluginName": "Demo",
            "searchId": "web",
            "name": "Web",
            "description": "",
            "reads": false,
            "keyOptional": false,
            "needUrl": false,
            "keysUrl": "",
            "providerId": "",
            "enabled": true,
            "fallbackOnly": false,
            "order": 0,
            "timeoutSecs": 15,
            "modes": ["fast", "balanced", "full"]
        }))
        .unwrap();
        assert!(view.searches, "older payloads default searches to true");
        assert!(!view.read_priority);
        assert!(!view.no_key, "older payloads default noKey to false");

        let read_only: PluginSearchSourceView = serde_json::from_value(serde_json::json!({
            "sourceKey": "builtin:search-x:github",
            "pluginId": "builtin:search-x",
            "pluginName": "SearchX",
            "searchId": "github",
            "name": "GitHub",
            "description": "",
            "reads": true,
            "searches": false,
            "readPriority": true,
            "keyOptional": true,
            "needUrl": false,
            "keysUrl": "",
            "providerId": "",
            "enabled": true,
            "fallbackOnly": false,
            "order": 0,
            "timeoutSecs": 15,
            "modes": ["fast", "balanced", "full"]
        }))
        .unwrap();
        assert!(!read_only.searches);
        assert!(read_only.read_priority);
    }

    #[test]
    fn listing_view_uses_camel_case() {
        let view = PluginSearchListingView {
            sources: Vec::new(),
            cache_entries: 3,
            endpoint_url: "http://127.0.0.1:1/mcp/plugins".to_string(),
            gateway_running: true,
            mcp_server_id: "srv".to_string(),
            mcp_synced: true,
        };
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["cacheEntries"], 3);
        assert_eq!(value["endpointUrl"], "http://127.0.0.1:1/mcp/plugins");
        assert_eq!(value["gatewayRunning"], true);
        assert_eq!(value["mcpServerId"], "srv");
        assert_eq!(value["mcpSynced"], true);
        assert!(value.get("cache_entries").is_none());
    }

    #[test]
    fn request_deserializes_from_the_frontend_camel_case_shape() {
        let request: PluginWebSearchRequest = serde_json::from_value(serde_json::json!({
            "queries": ["rust"],
            "mode": "fast",
            "channels": ["demo:web"],
            "limit": 5,
            "noCache": true
        }))
        .unwrap();
        assert_eq!(request.queries, vec!["rust"]);
        assert_eq!(request.mode.as_deref(), Some("fast"));
        assert_eq!(request.channels, Some(vec!["demo:web".to_string()]));
        assert_eq!(request.limit, Some(5));
        assert_eq!(request.no_cache, Some(true));
    }
}
