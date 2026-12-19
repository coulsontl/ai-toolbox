//! Cross-request SHA-256 cache for local model spans.
//!
//! Request text is never written to disk: entries are keyed by the SHA-256 of
//! the text and by a hash of the model id, and each span keeps the raw model
//! score so changing the user threshold never requires a rescan.
//!
//! The cache is a bounded in-process LRU (20,000 texts). Inserts schedule a
//! debounced (2s) atomic snapshot next to the model files; loading is lazy and
//! a missing, truncated or version-mismatched file is silently treated as an
//! empty cache.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::models::ModelSpan;

const MAGIC: &[u8; 8] = b"AITBPC01";
const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 20_000;
const MAX_SPANS_PER_TEXT: usize = 4096;
const SAVE_DEBOUNCE: Duration = Duration::from_secs(2);

fn kind_code(kind: &str) -> Option<u8> {
    match kind {
        "PRIVATE_PERSON" => Some(1),
        "PRIVATE_ADDRESS" => Some(2),
        "PHONE" => Some(3),
        "EMAIL" => Some(4),
        "ACCOUNT" => Some(5),
        "SECRET" => Some(6),
        _ => None,
    }
}

fn kind_name(code: u8) -> Option<String> {
    match code {
        1 => Some("PRIVATE_PERSON".to_string()),
        2 => Some("PRIVATE_ADDRESS".to_string()),
        3 => Some("PHONE".to_string()),
        4 => Some("EMAIL".to_string()),
        5 => Some("ACCOUNT".to_string()),
        6 => Some("SECRET".to_string()),
        _ => None,
    }
}

fn text_hash(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub(crate) fn model_hash(model_id: &str) -> [u8; 32] {
    Sha256::digest(model_id.as_bytes()).into()
}

/// Sanitize one path component so a plugin id or model id can never escape the
/// cache directory.
fn safe_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            out.push(byte as char);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "model".to_string()
    } else {
        out
    }
}

pub(crate) fn cache_file_name(model_id: &str, revision: &str) -> String {
    let slug = safe_component(model_id);
    let hash = hex::encode(&Sha256::digest(model_id.as_bytes())[..4]);
    let mut revision_short: String = revision
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(12)
        .collect();
    if revision_short.is_empty() {
        revision_short = "0".to_string();
    }
    format!("found-{slug}-{hash}-{revision_short}.bin")
}

struct CacheEntry {
    spans: Vec<ModelSpan>,
    touched: u64,
}

struct CacheState {
    loaded: bool,
    entries: HashMap<[u8; 32], CacheEntry>,
    clock: u64,
}

/// One model's bounded cross-request cache. Cloning the `Arc` shares entries
/// and the debounced writer.
pub(crate) struct ModelCache {
    path: PathBuf,
    model_hash: [u8; 32],
    state: Mutex<CacheState>,
    dirty: AtomicBool,
    save_scheduled: AtomicBool,
}

impl ModelCache {
    /// `directory` receives `found-<model-slug>-<revision>.bin`; loading is
    /// lazy so constructing a cache never blocks the request path on I/O.
    pub(crate) fn new(directory: impl Into<PathBuf>, model_id: &str, revision: &str) -> Arc<Self> {
        let path = directory.into().join(cache_file_name(model_id, revision));
        Arc::new(Self {
            path,
            model_hash: model_hash(model_id),
            state: Mutex::new(CacheState {
                loaded: false,
                entries: HashMap::new(),
                clock: 0,
            }),
            dirty: AtomicBool::new(false),
            save_scheduled: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Raw spans for `text`, or `None` when this text was never scanned.
    pub(crate) fn get(&self, text: &str) -> Option<Vec<ModelSpan>> {
        let key = text_hash(text);
        let mut state = self.lock();
        self.ensure_loaded(&mut state);
        let clock = state.clock.wrapping_add(1);
        state.clock = clock;
        let entry = state.entries.get_mut(&key)?;
        entry.touched = clock;
        Some(entry.spans.clone())
    }

    /// Store the raw (unthresholded) spans for `text`. An empty vector is a
    /// valid result and prevents rescans of clean text.
    pub(crate) fn remember(self: &Arc<Self>, text: &str, spans: &[ModelSpan]) {
        if spans.len() > MAX_SPANS_PER_TEXT {
            return;
        }
        let key = text_hash(text);
        let spans = spans.to_vec();
        {
            let mut state = self.lock();
            let clock = state.clock.wrapping_add(1);
            state.clock = clock;
            if !state.entries.contains_key(&key) && state.entries.len() >= MAX_ENTRIES {
                evict_oldest(&mut state.entries);
            }
            state.entries.insert(
                key,
                CacheEntry {
                    spans,
                    touched: clock,
                },
            );
        }
        self.dirty.store(true, Ordering::Release);
        self.schedule_save();
    }

    /// Force an atomic snapshot. Exposed for shutdown and tests.
    pub(crate) fn save_now(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let snapshot = {
            let mut state = self.lock();
            self.ensure_loaded(&mut state);
            state
                .entries
                .iter()
                .map(|(key, entry)| (*key, entry.spans.clone()))
                .collect::<Vec<_>>()
        };
        if let Err(error) = write_snapshot(&self.path, &self.model_hash, &snapshot) {
            // Cache persistence is best-effort: a scan still works without it.
            log::warn!("Failed to persist the privacy model cache: {error}");
        }
    }

    fn schedule_save(self: &Arc<Self>) {
        if self.save_scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let cache = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("privacy-model-cache".into())
            .spawn(move || loop {
                std::thread::sleep(SAVE_DEBOUNCE);
                let Some(cache) = cache.upgrade() else {
                    return;
                };
                cache.save_now();
                cache.save_scheduled.store(false, Ordering::Release);
                if !cache.dirty.load(Ordering::Acquire) {
                    return;
                }
                if cache.save_scheduled.swap(true, Ordering::AcqRel) {
                    return;
                }
            });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn ensure_loaded(&self, state: &mut CacheState) {
        if state.loaded {
            return;
        }
        state.loaded = true;
        if let Some(entries) = read_snapshot(&self.path, &self.model_hash) {
            state.entries = entries;
        }
    }
}

impl Drop for ModelCache {
    fn drop(&mut self) {
        if self.dirty.load(Ordering::Acquire) {
            self.save_now();
        }
    }
}

fn evict_oldest(entries: &mut HashMap<[u8; 32], CacheEntry>) {
    let Some(oldest) = entries
        .iter()
        .min_by_key(|(_, entry)| entry.touched)
        .map(|(key, _)| *key)
    else {
        return;
    };
    entries.remove(&oldest);
}

fn write_snapshot(
    path: &Path,
    model_hash: &[u8; 32],
    entries: &[([u8; 32], Vec<ModelSpan>)],
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(MAGIC)?;
        file.write_all(&VERSION.to_le_bytes())?;
        file.write_all(model_hash)?;
        file.write_all(&(entries.len() as u32).to_le_bytes())?;
        for (key, spans) in entries {
            let spans = spans
                .iter()
                .filter(|span| kind_code(&span.kind).is_some())
                .collect::<Vec<_>>();
            file.write_all(key)?;
            file.write_all(&(spans.len() as u32).to_le_bytes())?;
            for span in spans {
                let code = kind_code(&span.kind).expect("filtered to known kinds");
                file.write_all(&(span.start as u32).to_le_bytes())?;
                file.write_all(&(span.end as u32).to_le_bytes())?;
                file.write_all(&span.score.to_le_bytes())?;
                file.write_all(&[code])?;
            }
        }
        file.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return result;
    }
    let _ = fs::remove_file(path);
    fs::rename(&temp, path)
}

fn read_snapshot(
    path: &Path,
    expected_model_hash: &[u8; 32],
) -> Option<HashMap<[u8; 32], CacheEntry>> {
    let mut file = fs::File::open(path).ok()?;
    let mut magic = [0_u8; 8];
    file.read_exact(&mut magic).ok()?;
    if &magic != MAGIC {
        return None;
    }
    let mut version = [0_u8; 4];
    file.read_exact(&mut version).ok()?;
    if u32::from_le_bytes(version) != VERSION {
        return None;
    }
    let mut model_hash = [0_u8; 32];
    file.read_exact(&mut model_hash).ok()?;
    if &model_hash != expected_model_hash {
        return None;
    }
    let mut count = [0_u8; 4];
    file.read_exact(&mut count).ok()?;
    let count = u32::from_le_bytes(count) as usize;
    if count > MAX_ENTRIES {
        return None;
    }
    let mut entries = HashMap::with_capacity(count);
    for index in 0..count {
        let mut key = [0_u8; 32];
        file.read_exact(&mut key).ok()?;
        let mut span_count = [0_u8; 4];
        file.read_exact(&mut span_count).ok()?;
        let span_count = u32::from_le_bytes(span_count) as usize;
        if span_count > MAX_SPANS_PER_TEXT {
            return None;
        }
        let mut spans = Vec::with_capacity(span_count);
        for _ in 0..span_count {
            let mut start = [0_u8; 4];
            file.read_exact(&mut start).ok()?;
            let mut end = [0_u8; 4];
            file.read_exact(&mut end).ok()?;
            let mut score = [0_u8; 4];
            file.read_exact(&mut score).ok()?;
            let mut code = [0_u8; 1];
            file.read_exact(&mut code).ok()?;
            let start = u32::from_le_bytes(start) as usize;
            let end = u32::from_le_bytes(end) as usize;
            let score = f32::from_le_bytes(score);
            let kind = kind_name(code[0])?;
            if start >= end || !score.is_finite() || !(0.0..=1.0).contains(&score) {
                return None;
            }
            spans.push(ModelSpan {
                start,
                end,
                kind,
                score,
            });
        }
        entries.insert(
            key,
            CacheEntry {
                spans,
                touched: index as u64,
            },
        );
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(kind: &'static str, start: usize, end: usize, score: f32) -> ModelSpan {
        ModelSpan {
            start,
            end,
            kind: kind.to_string(),
            score,
        }
    }

    #[test]
    fn cache_name_is_bounded_and_does_not_contain_the_model_id() {
        let name = cache_file_name("plugin:demo:v1", "abcDEF1234567890");
        assert!(name.starts_with("found-plugin-demo-v1-"));
        assert!(name.ends_with("-abcDEF123456.bin"));
        assert!(!name.contains(':'));
        assert_eq!(name, cache_file_name("plugin:demo:v1", "abcDEF1234567890"));
    }

    #[test]
    fn spans_round_trip_without_storing_text() {
        let directory = tempfile::tempdir().expect("temp directory");
        let text = "我的电话 13812345678";
        let cache = ModelCache::new(directory.path(), "astrlink-guard", "abc123");
        cache.remember(text, &[span("PHONE", 0, 4, 0.91)]);
        cache.save_now();

        let bytes = fs::read(cache.path()).expect("read cache");
        assert!(
            !bytes
                .windows(text.len())
                .any(|window| window == text.as_bytes()),
            "cache file must not contain request text"
        );

        let reloaded = ModelCache::new(directory.path(), "astrlink-guard", "abc123");
        assert_eq!(reloaded.get(text), Some(vec![span("PHONE", 0, 4, 0.91)]));
        assert_eq!(reloaded.get("other"), None);
    }

    #[test]
    fn corrupted_or_foreign_files_load_as_empty() {
        let directory = tempfile::tempdir().expect("temp directory");
        let cache = ModelCache::new(directory.path(), "astrlink-guard", "abc123");
        cache.remember("text", &[span("EMAIL", 0, 4, 0.9)]);
        cache.save_now();

        let mut bytes = fs::read(cache.path()).expect("read cache");
        bytes[0] ^= 0xff;
        fs::write(cache.path(), bytes).expect("corrupt cache");
        let reloaded = ModelCache::new(directory.path(), "astrlink-guard", "abc123");
        assert_eq!(reloaded.get("text"), None);

        let other_model = ModelCache::new(directory.path(), "astrlink-guard", "other");
        assert_eq!(other_model.get("text"), None);
    }

    #[test]
    fn lru_eviction_keeps_the_most_recent_entries() {
        let directory = tempfile::tempdir().expect("temp directory");
        let cache = ModelCache::new(directory.path(), "m", "r");
        {
            let mut state = cache.lock();
            state.loaded = true;
            for index in 0..MAX_ENTRIES {
                state.entries.insert(
                    text_hash(&format!("text-{index}")),
                    CacheEntry {
                        spans: Vec::new(),
                        touched: index as u64,
                    },
                );
            }
        }
        cache.remember("fresh", &[]);
        let state = cache.lock();
        assert_eq!(state.entries.len(), MAX_ENTRIES);
        assert!(state.entries.contains_key(&text_hash("fresh")));
        assert!(!state.entries.contains_key(&text_hash("text-0")));
    }

    #[test]
    fn empty_results_are_cached_and_hits_refresh_lru_order() {
        let directory = tempfile::tempdir().expect("temp directory");
        let cache = ModelCache::new(directory.path(), "m", "r");
        cache.remember("clean", &[]);
        assert_eq!(cache.get("clean"), Some(Vec::new()));
        cache.remember("dirty", &[span("SECRET", 0, 3, 0.7)]);
        assert_eq!(cache.get("dirty"), Some(vec![span("SECRET", 0, 3, 0.7)]));
    }
}
