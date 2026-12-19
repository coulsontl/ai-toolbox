//! In-process query cache for the web search hub.
//!
//! Mirrors `search-x`'s bounded cache: entries carry their own expiry (TTL) and
//! the map never grows past `max_entries` (the entry closest to expiry is
//! evicted first). Cache access is best-effort, so a poisoned mutex never takes
//! the host down.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::types::PluginWebSearchQueryResult;

struct CacheEntry {
    result: PluginWebSearchQueryResult,
    expires_at: Instant,
}

pub struct QueryCache {
    entries: Mutex<HashMap<String, CacheEntry>>,
}

impl Default for QueryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, key: &str) -> Option<PluginWebSearchQueryResult> {
        let mut entries = self.lock();
        match entries.get(key) {
            Some(entry) if entry.expires_at > Instant::now() => Some(entry.result.clone()),
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn put(
        &self,
        key: String,
        result: PluginWebSearchQueryResult,
        ttl: Duration,
        max_entries: usize,
    ) {
        let mut entries = self.lock();
        let now = Instant::now();
        entries.retain(|_, entry| entry.expires_at > now);
        let max_entries = max_entries.max(1);
        while entries.len() >= max_entries {
            let Some(oldest_key) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            entries.remove(&oldest_key);
        }
        entries.insert(
            key,
            CacheEntry {
                result,
                expires_at: now + ttl,
            },
        );
    }

    /// Drop every cached query. Returns how many entries were removed.
    pub fn clear(&self) -> usize {
        let mut entries = self.lock();
        let cleared = entries.len();
        entries.clear();
        cleared
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(query: &str) -> PluginWebSearchQueryResult {
        PluginWebSearchQueryResult {
            query: query.to_string(),
            ..PluginWebSearchQueryResult::default()
        }
    }

    #[test]
    fn stores_and_expires_entries() {
        let expired = QueryCache::new();
        expired.put("k".to_string(), result("q"), Duration::from_secs(0), 10);
        assert!(expired.get("k").is_none());
        assert_eq!(expired.len(), 0);

        let cache = QueryCache::new();
        cache.put("k".to_string(), result("q"), Duration::from_secs(60), 10);
        assert_eq!(cache.get("k").unwrap().query, "q");
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn evicts_when_full() {
        let cache = QueryCache::new();
        cache.put("a".to_string(), result("a"), Duration::from_secs(60), 2);
        cache.put("b".to_string(), result("b"), Duration::from_secs(60), 2);
        cache.put("c".to_string(), result("c"), Duration::from_secs(60), 2);
        assert_eq!(cache.len(), 2);
        assert!(cache.get("c").is_some());
    }

    #[test]
    fn clear_reports_the_number_of_removed_entries() {
        let cache = QueryCache::new();
        cache.put("a".to_string(), result("a"), Duration::from_secs(60), 10);
        cache.put("b".to_string(), result("b"), Duration::from_secs(60), 10);
        assert_eq!(cache.clear(), 2);
        assert_eq!(cache.clear(), 0);
        assert!(cache.is_empty());
    }
}
