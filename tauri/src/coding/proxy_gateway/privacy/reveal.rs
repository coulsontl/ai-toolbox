//! Opt-in, in-memory originals for the request-detail hit list.
//!
//! Nothing here is persisted or logged. `PrivacyDetail` and the JSONL/SQLite
//! records keep only previews; an original is cloned out of this store solely
//! when the user explicitly asks for it in the request detail view.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Originals are readable for half an hour after the detail is recorded.
const REVEAL_TTL: Duration = Duration::from_secs(30 * 60);
/// At most this many requests stay readable; the oldest entry is evicted.
const MAX_REVEAL_REQUESTS: usize = 256;
/// Total original bytes across every remembered request.
const MAX_REVEAL_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// A single original larger than this is not kept.
const MAX_REVEAL_VALUE_BYTES: usize = 64 * 1024;

struct Entry {
    trace_id: String,
    stored_at: Instant,
    /// Index-aligned with `PrivacyDetail.hits`.
    values: Vec<Option<String>>,
    bytes: usize,
}

#[derive(Default)]
struct RevealStore {
    entries: VecDeque<Entry>,
    total_bytes: usize,
}

impl RevealStore {
    fn remember(&mut self, trace_id: &str, originals: &[String], now: Instant) {
        if trace_id.is_empty() || originals.is_empty() {
            return;
        }
        self.expire(now);
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.trace_id == trace_id)
        {
            if let Some(entry) = self.entries.remove(index) {
                self.total_bytes -= entry.bytes;
            }
        }
        let mut bytes = 0usize;
        let values = originals
            .iter()
            .map(|original| {
                // A position that cannot fit the per-value or total budget is
                // still part of the alignment, so it stays as `None`.
                if original.len() > MAX_REVEAL_VALUE_BYTES
                    || bytes.saturating_add(original.len()) > MAX_REVEAL_TOTAL_BYTES
                {
                    None
                } else {
                    bytes += original.len();
                    Some(original.clone())
                }
            })
            .collect();
        self.entries.push_back(Entry {
            trace_id: trace_id.to_string(),
            stored_at: now,
            values,
            bytes,
        });
        self.total_bytes += bytes;
        while self.entries.len() > MAX_REVEAL_REQUESTS || self.total_bytes > MAX_REVEAL_TOTAL_BYTES
        {
            let Some(removed) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes -= removed.bytes;
        }
    }

    fn values(&mut self, trace_id: &str, now: Instant) -> Option<Vec<Option<String>>> {
        self.expire(now);
        self.entries
            .iter()
            .find(|entry| entry.trace_id == trace_id)
            .map(|entry| entry.values.clone())
    }

    fn expire(&mut self, now: Instant) {
        while let Some(front) = self.entries.front() {
            if now.saturating_duration_since(front.stored_at) < REVEAL_TTL {
                break;
            }
            let Some(removed) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes -= removed.bytes;
        }
    }
}

static REVEAL_STORE: OnceLock<Mutex<RevealStore>> = OnceLock::new();

fn store() -> &'static Mutex<RevealStore> {
    REVEAL_STORE.get_or_init(|| Mutex::new(RevealStore::default()))
}

/// Remembers the originals for one recorded request, indexed like its hits.
pub(crate) fn remember(trace_id: &str, originals: &[String]) {
    if trace_id.is_empty() || originals.is_empty() {
        return;
    }
    if let Ok(mut store) = store().lock() {
        store.remember(trace_id, originals, Instant::now());
    }
}

/// Returns the still-valid originals for one trace id, or `None` after expiry.
pub(crate) fn values(trace_id: &str) -> Option<Vec<Option<String>>> {
    if trace_id.is_empty() {
        return None;
    }
    store().lock().ok()?.values(trace_id, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn remembers_and_clones_originals_by_trace_id() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        store.remember("trace-a", &strings(&["sk-test", "user@example.com"]), now);

        assert_eq!(
            store.values("trace-a", now),
            Some(vec![
                Some("sk-test".to_string()),
                Some("user@example.com".to_string())
            ])
        );
        assert_eq!(store.values("trace-missing", now), None);
        assert_eq!(store.values("", now), None);

        // Empty arguments are no-ops rather than empty entries.
        store.remember("", &strings(&["value"]), now);
        store.remember("trace-empty", &[], now);
        assert_eq!(store.values("trace-empty", now), None);
    }

    #[test]
    fn overwrites_the_same_trace_id_with_fresh_values() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        store.remember("trace", &strings(&["first"]), now);
        store.remember("trace", &strings(&["second"]), now);

        assert_eq!(
            store.values("trace", now),
            Some(vec![Some("second".to_string())])
        );
        assert_eq!(store.entries.len(), 1);
    }

    #[test]
    fn expires_entries_after_the_ttl() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        store.remember("trace", &strings(&["value"]), now);

        let almost_expired = now + REVEAL_TTL - Duration::from_millis(1);
        assert!(store.values("trace", almost_expired).is_some());
        assert_eq!(store.values("trace", now + REVEAL_TTL), None);
        assert!(store.entries.is_empty());
        assert_eq!(store.total_bytes, 0);
    }

    #[test]
    fn evicts_the_oldest_request_when_the_count_limit_is_reached() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        for index in 0..MAX_REVEAL_REQUESTS {
            store.remember(&format!("trace-{index}"), &strings(&["value"]), now);
        }
        store.remember("trace-new", &strings(&["value"]), now);

        assert_eq!(store.values("trace-0", now), None);
        assert!(store.values("trace-1", now).is_some());
        assert!(store.values("trace-new", now).is_some());
        assert_eq!(store.entries.len(), MAX_REVEAL_REQUESTS);
    }

    #[test]
    fn drops_a_single_original_over_the_value_limit() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        let too_large = "x".repeat(MAX_REVEAL_VALUE_BYTES + 1);
        let exactly_at_limit = "y".repeat(MAX_REVEAL_VALUE_BYTES);
        store.remember("trace", &[too_large.clone(), exactly_at_limit.clone()], now);

        assert_eq!(
            store.values("trace", now),
            Some(vec![None, Some(exactly_at_limit)])
        );
        assert_eq!(store.total_bytes, MAX_REVEAL_VALUE_BYTES);
    }

    #[test]
    fn caps_the_total_bytes_and_evicts_older_requests() {
        let now = Instant::now();
        let mut store = RevealStore::default();
        let value = "a".repeat(MAX_REVEAL_VALUE_BYTES);
        // 64 values fill the 4 MiB budget exactly; the 65th would cross it.
        let originals = vec![value.clone(); 65];

        store.remember("trace", &originals, now);
        let values = store.values("trace", now).unwrap();
        assert_eq!(values.len(), 65);
        assert!(values[..64]
            .iter()
            .all(|original| original.as_deref() == Some(value.as_str())));
        assert_eq!(values[64], None);
        assert_eq!(store.total_bytes, MAX_REVEAL_TOTAL_BYTES);

        // A second request drops the older one so the total never exceeds 4 MiB.
        store.remember("trace-new", &[value.clone()], now);
        assert_eq!(store.values("trace", now), None);
        assert_eq!(store.values("trace-new", now), Some(vec![Some(value)]));
        assert_eq!(store.total_bytes, MAX_REVEAL_VALUE_BYTES);
    }
}
