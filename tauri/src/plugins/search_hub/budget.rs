//! MCP output budget helpers, ported from `search-x`.
//!
//! MCP clients put a tool result straight into the model context, so the
//! plugin MCP server applies a much smaller budget than the desktop RPC surface:
//! each hit's content is clipped to `mcpMaxContentChars`, each page's content to
//! a per-URL fair share, and the serialized payload is trimmed from the tail
//! until it fits `mcpMaxResponseChars`. Every truncation counts Unicode
//! characters (`chars()`) instead of bytes, so multi-byte CJK / emoji text is
//! never split mid-codepoint.

use serde::Serialize;

use super::types::{PluginWebFetchResponse, PluginWebSearchResponse};

/// Truncate `text` to at most `limit` Unicode characters.
pub fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

/// Serialized JSON length in Unicode characters (the unit the MCP budget uses).
pub fn serialized_chars<T: Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_string(value)
        .map(|text| text.chars().count())
        .unwrap_or(0)
}

/// Single-page fetches keep the full per-page cap; multi-page fetches split the
/// total response budget evenly so trailing pages are not dropped immediately.
pub fn dynamic_fetch_page_cap(
    url_count: usize,
    max_response_chars: usize,
    max_fetch_content_chars: usize,
) -> usize {
    if url_count <= 1 {
        return max_fetch_content_chars;
    }
    let fair_share = (max_response_chars / url_count)
        .saturating_sub(300)
        .max(2_000);
    max_fetch_content_chars.min(fair_share)
}

/// Apply the MCP search budget in place: clip each hit, then drop results from
/// the query that currently has the most results (lowest-ranked tail first)
/// until the serialized response fits `max_response_chars`.
pub fn cap_search_response(
    response: &mut PluginWebSearchResponse,
    max_response_chars: usize,
    max_content_chars: usize,
) {
    for query in &mut response.queries {
        let mut content_truncated = false;
        for hit in &mut query.results {
            if hit.content.chars().count() > max_content_chars {
                hit.content = truncate_chars(&hit.content, max_content_chars);
                content_truncated = true;
            }
        }
        if content_truncated {
            query.truncated = true;
        }
    }

    while serialized_chars(response) > max_response_chars {
        let Some(index) = response
            .queries
            .iter()
            .enumerate()
            .max_by_key(|(_, query)| query.results.len())
            .map(|(index, _)| index)
        else {
            break;
        };
        let Some(query) = response.queries.get_mut(index) else {
            break;
        };
        if query.results.pop().is_none() {
            break;
        }
        query.truncated = true;
        query.omitted_results = query.omitted_results.saturating_add(1);
    }
}

/// Apply the MCP fetch budget in place: clip each page to the fair per-page cap,
/// then drop pages from the tail until the serialized response fits.
pub fn cap_fetch_response(
    response: &mut PluginWebFetchResponse,
    max_response_chars: usize,
    max_fetch_content_chars: usize,
) {
    let page_cap = dynamic_fetch_page_cap(
        response.pages.len().max(1),
        max_response_chars,
        max_fetch_content_chars,
    );
    let mut content_truncated = false;
    for page in &mut response.pages {
        if page.content.chars().count() > page_cap {
            page.content = truncate_chars(&page.content, page_cap);
            page.truncated = true;
            content_truncated = true;
        }
    }
    if content_truncated {
        response.truncated = true;
    }

    while serialized_chars(response) > max_response_chars {
        if response.pages.pop().is_none() {
            break;
        }
        response.omitted_pages = response.omitted_pages.saturating_add(1);
        response.truncated = true;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::plugins::search_hub::types::{
        PluginWebFetchPage, PluginWebFetchResponse, PluginWebSearchHit, PluginWebSearchQueryResult,
        PluginWebSearchResponse,
    };

    fn hit(index: usize, content: String) -> PluginWebSearchHit {
        PluginWebSearchHit {
            title: format!("title {index}"),
            url: format!("https://example.com/{index}"),
            content,
            published_at: None,
            sources: vec!["demo:web".to_string()],
            score: 1.0 / (60.0 + index as f64),
        }
    }

    fn page(index: usize, content: String) -> PluginWebFetchPage {
        PluginWebFetchPage {
            url: format!("https://example.com/{index}"),
            title: format!("title {index}"),
            content,
            channel: "demo:read".to_string(),
            elapsed_ms: 1,
            truncated: false,
            error: None,
        }
    }

    #[test]
    fn truncate_chars_is_character_safe() {
        assert_eq!(truncate_chars("abcdef", 3), "abc");
        assert_eq!(truncate_chars("中文内容", 2), "中文");
        assert_eq!(truncate_chars("短", 10), "短");
        assert_eq!(truncate_chars("😀😀😀", 2), "😀😀");
        // The result is always valid UTF-8 and never exceeds the char budget.
        let cut = truncate_chars("中文内容abc", 3);
        assert_eq!(cut, "中文内");
        assert_eq!(cut.chars().count(), 3);
    }

    #[test]
    fn serialized_chars_counts_unicode_characters() {
        assert_eq!(serialized_chars(&json!("中文")), 4);
        assert_eq!(serialized_chars(&json!("ab")), 4);
    }

    #[test]
    fn search_payload_respects_total_and_content_limits() {
        let results: Vec<PluginWebSearchHit> = (0..20)
            .map(|index| hit(index, "x".repeat(8_000)))
            .collect();
        let mut response = PluginWebSearchResponse {
            mode: "balanced".to_string(),
            queries: vec![PluginWebSearchQueryResult {
                query: "q".to_string(),
                results,
                channels: vec!["test".to_string()],
                channel_elapsed_ms: HashMap::new(),
                cached: false,
                elapsed_ms: 1,
                errors: Vec::new(),
                truncated: false,
                omitted_results: 0,
            }],
            elapsed_ms: 1,
        };

        cap_search_response(&mut response, 10_000, 1_500);

        assert!(serialized_chars(&response) <= 10_000);
        assert!(response.queries[0].truncated);
        assert!(response.queries[0].omitted_results > 0);
        assert!(response.queries[0].results.len() < 20);
        assert_eq!(response.queries[0].results[0].content.chars().count(), 1_500);
    }

    #[test]
    fn search_content_truncation_is_utf8_safe() {
        let mut response = PluginWebSearchResponse {
            mode: "balanced".to_string(),
            queries: vec![PluginWebSearchQueryResult {
                query: "q".to_string(),
                results: vec![hit(0, "中".repeat(100))],
                ..PluginWebSearchQueryResult::default()
            }],
            elapsed_ms: 1,
        };

        cap_search_response(&mut response, 50_000, 10);

        let content = &response.queries[0].results[0].content;
        assert_eq!(content.chars().count(), 10);
        assert_eq!(content, &"中".repeat(10));
        assert_eq!(content.len(), 30);
        assert!(response.queries[0].truncated);
        assert_eq!(response.queries[0].omitted_results, 0);
    }

    #[test]
    fn search_budget_drops_from_the_query_with_the_most_results() {
        let query_result = |name: &str, count: usize| PluginWebSearchQueryResult {
            query: name.to_string(),
            results: (0..count).map(|index| hit(index, "x".repeat(100))).collect(),
            ..PluginWebSearchQueryResult::default()
        };
        let mut response = PluginWebSearchResponse {
            mode: "balanced".to_string(),
            queries: vec![query_result("big", 10), query_result("small", 2)],
            elapsed_ms: 1,
        };

        cap_search_response(&mut response, 2_500, 1_500);

        assert!(serialized_chars(&response) <= 2_500);
        assert!(response.queries[0].omitted_results > 0);
        assert_eq!(response.queries[1].omitted_results, 0);
        assert_eq!(response.queries[1].results.len(), 2);
        assert!(response.queries[0].truncated);
    }

    #[test]
    fn fetch_payload_respects_total_and_content_limits() {
        let pages: Vec<PluginWebFetchPage> = (0..3)
            .map(|index| page(index, "y".repeat(10_000)))
            .collect();
        let mut response = PluginWebFetchResponse {
            pages,
            elapsed_ms: 1,
            truncated: false,
            omitted_pages: 0,
        };

        cap_fetch_response(&mut response, 5_000, 4_000);

        assert!(serialized_chars(&response) <= 5_000);
        assert!(response.truncated);
        assert!(response.omitted_pages >= 1);
        assert!(response.pages[0].content.chars().count() <= 4_000);
        assert!(response.pages[0].truncated);
    }

    #[test]
    fn fetch_content_truncation_is_utf8_safe() {
        let mut response = PluginWebFetchResponse {
            pages: vec![page(0, "页".repeat(25_000))],
            elapsed_ms: 1,
            truncated: false,
            omitted_pages: 0,
        };

        // One page keeps the full per-page cap (10_000), not a fair share.
        cap_fetch_response(&mut response, 50_000, 10_000);

        let content = &response.pages[0].content;
        assert_eq!(content.chars().count(), 10_000);
        assert_eq!(content.len(), 30_000);
        assert!(response.pages[0].truncated);
        assert!(response.truncated);
        assert_eq!(response.omitted_pages, 0);
    }

    #[test]
    fn fetch_drops_pages_from_the_tail_when_over_budget() {
        let mut response = PluginWebFetchResponse {
            pages: (0..3)
                .map(|index| page(index, "z".repeat(500)))
                .collect(),
            elapsed_ms: 1,
            truncated: false,
            omitted_pages: 0,
        };

        cap_fetch_response(&mut response, 1_000, 10_000);

        assert!(serialized_chars(&response) <= 1_000);
        assert!(response.truncated);
        assert_eq!(response.omitted_pages, 2);
        assert_eq!(response.pages.len(), 1);
        assert_eq!(response.pages[0].url, "https://example.com/0");
    }

    #[test]
    fn dynamic_fetch_cap_gives_full_single_page_and_splits_multi_pages() {
        assert_eq!(dynamic_fetch_page_cap(1, 50_000, 10_000), 10_000);
        assert_eq!(dynamic_fetch_page_cap(2, 50_000, 10_000), 10_000);
        assert_eq!(dynamic_fetch_page_cap(10, 50_000, 10_000), 4_700);
    }
}
