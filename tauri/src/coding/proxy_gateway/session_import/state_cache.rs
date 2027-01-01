//! In-memory caches for the session-usage sync pipeline.
//!
//! The sync pass used to deserialize every `usage_session_state` row at the
//! start of each run and compare full states for unchanged files. This module
//! keeps a lightweight per-database metadata index plus lazy point/prefix
//! loaders so an idle sync reads no state rows at all, and adds small gates for
//! cost reconciliation and external SQLite stores that avoid reopening sources
//! whose on-disk stamp and inputs did not change.
//!
//! Every cache entry is tagged with [`STATE_CACHE_EPOCH`]. Any write outside the
//! pipeline's own transactions ([`super::save_state`], backup restore, usage
//! clearing, archived contributions) calls [`invalidate_caches`] so the next
//! pass rebuilds the index from SQLite instead of trusting stale metadata.

use super::{modified_nanos, SourceState, SqliteDbState};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// How many database instances the process keeps indexed at once. Tests open
/// many short-lived in-memory databases; trimming the oldest arbitrary entry
/// keeps the map bounded without an LRU structure.
#[cfg(not(test))]
const MAX_CACHED_DATABASES: usize = 16;

/// Test builds run hundreds of in-memory databases in parallel; a tiny
/// capacity would evict a test's own entry between two of its sync passes.
#[cfg(test)]
const MAX_CACHED_DATABASES: usize = 65_536;

/// Process-wide invalidation generation shared by every in-memory cache.
static STATE_CACHE_EPOCH: AtomicU64 = AtomicU64::new(1);

fn current_epoch() -> u64 {
    STATE_CACHE_EPOCH.load(Ordering::Acquire)
}

/// Call counters observed by deterministic cache tests. They are keyed by
/// database instance so parallel tests never observe each other's sync passes,
/// and compiled only for test builds.
#[cfg(test)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CacheTestMetrics {
    pub build_index_calls: u64,
    pub load_single_state_calls: u64,
    pub load_prefix_calls: u64,
    pub load_prefix_rows: u64,
    pub named_probes: HashMap<String, u64>,
}

#[cfg(test)]
impl CacheTestMetrics {
    pub(super) fn probe(&self, name: &str) -> u64 {
        self.named_probes.get(name).copied().unwrap_or(0)
    }
}

#[cfg(test)]
fn cache_test_metrics() -> &'static Mutex<HashMap<u64, CacheTestMetrics>> {
    static METRICS: OnceLock<Mutex<HashMap<u64, CacheTestMetrics>>> = OnceLock::new();
    METRICS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn update_cache_test_metrics(db_instance_id: u64, update: impl FnOnce(&mut CacheTestMetrics)) {
    let mut guard = cache_test_metrics()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    update(guard.entry(db_instance_id).or_default());
}

#[cfg(test)]
pub(super) fn test_reset_cache_metrics(db: &SqliteDbState) {
    let mut guard = cache_test_metrics()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(db.instance_id(), CacheTestMetrics::default());
}

#[cfg(test)]
pub(super) fn test_cache_metrics(db: &SqliteDbState) -> CacheTestMetrics {
    cache_test_metrics()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&db.instance_id())
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) fn test_record_named_probe(db: &SqliteDbState, name: &str) {
    update_cache_test_metrics(db.instance_id(), |metrics| {
        *metrics.named_probes.entry(name.to_string()).or_default() += 1;
    });
}

/// Keeps a metrics-sensitive test isolated from process-wide invalidations
/// triggered by other tests running in parallel: [`invalidate_caches`] waits
/// for this gate before bumping the shared epoch, otherwise an unrelated test
/// could clear this database's cached index mid-pass and make call counts
/// non-deterministic.
#[cfg(test)]
static TEST_INVALIDATION_GATE: OnceLock<Mutex<()>> = OnceLock::new();

#[cfg(test)]
pub(super) fn test_hold_cache_invalidations() -> std::sync::MutexGuard<'static, ()> {
    TEST_INVALIDATION_GATE
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Drop every cached ledger index and gate and advance the epoch so entries
/// written by an in-flight pass are never stored afterwards.
pub(crate) fn invalidate_caches() {
    #[cfg(test)]
    let _invalidation_gate = TEST_INVALIDATION_GATE
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    STATE_CACHE_EPOCH.fetch_add(1, Ordering::AcqRel);
    if let Some(cache) = LEDGER_INDEX_CACHE.get() {
        cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
    if let Some(gate) = COST_RECONCILIATION_GATE.get() {
        gate.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
    if let Some(gate) = EXTERNAL_DB_STAMP_GATE.get() {
        gate.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

/// Lightweight projection of one `SourceState` row. The full `records` and
/// `codex_snapshots` maps are never kept in the index; they are loaded on
/// demand through [`LazyLedger`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SourceMeta {
    pub parser_revision: u32,
    pub modified_nanos: u64,
    pub size: u64,
    pub pending: bool,
    pub has_records: bool,
    pub has_cumulative_usage: bool,
    pub auxiliary_fingerprint: Option<String>,
    pub cost_reconciliation_fingerprint: Option<String>,
    pub cost_reconciliation_sources: Vec<String>,
    pub scanned_runs: Option<BTreeMap<String, (u64, u64)>>,
}

impl SourceMeta {
    pub(super) fn from_state(state: &SourceState) -> Self {
        Self {
            parser_revision: state.parser_revision,
            modified_nanos: state.modified_nanos,
            size: state.size,
            pending: state.pending,
            has_records: !state.records.is_empty(),
            has_cumulative_usage: state.cumulative_usage.is_some(),
            auxiliary_fingerprint: state.auxiliary_fingerprint.clone(),
            cost_reconciliation_fingerprint: state.cost_reconciliation_fingerprint.clone(),
            cost_reconciliation_sources: state.cost_reconciliation_sources.clone(),
            scanned_runs: (!state.scanned_runs.is_empty()).then(|| state.scanned_runs.clone()),
        }
    }
}

/// Cached metadata index for one database instance.
struct LedgerIndexCache {
    epoch: u64,
    metas: HashMap<String, SourceMeta>,
    claimed_proxies: HashMap<String, String>,
}

static LEDGER_INDEX_CACHE: OnceLock<Mutex<HashMap<u64, LedgerIndexCache>>> = OnceLock::new();

fn ledger_index_cache() -> &'static Mutex<HashMap<u64, LedgerIndexCache>> {
    LEDGER_INDEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Read a single `usage_session_state` row by primary key.
pub(super) fn load_single_state(
    db: &SqliteDbState,
    source_id: &str,
) -> Result<Option<SourceState>, String> {
    #[cfg(test)]
    update_cache_test_metrics(db.instance_id(), |metrics| {
        metrics.load_single_state_calls += 1;
    });
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT json(data) FROM usage_session_state WHERE id = ?1",
            params![source_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| error.to_string())?
        .map(|value| {
            serde_json::from_str::<SourceState>(&value)
                .map_err(|error| format!("Invalid session sync state: {error}"))
        })
        .transpose()
    })
}

/// Per-pass view over the ledger index.
///
/// `metas` and `claimed_proxies` start from the cached index (or a streaming
/// cold build) and stay writable; full `SourceState` rows are loaded lazily and
/// handed back to the index through [`Self::record_committed`] after their
/// transaction commits.
pub(super) struct LazyLedger<'a> {
    db: &'a SqliteDbState,
    epoch_at_start: u64,
    metas: HashMap<String, SourceMeta>,
    claimed_proxies: HashMap<String, String>,
    loaded: HashMap<String, SourceState>,
    loaded_prefixes: HashSet<String>,
    dirty_tools: HashSet<String>,
}

impl<'a> LazyLedger<'a> {
    pub(super) fn open(db: &'a SqliteDbState) -> Result<Self, String> {
        let epoch = current_epoch();
        let db_instance_id = db.instance_id();
        // Take the cached index out instead of cloning it: `finish` hands it
        // back only when the epoch is still current. A pass that fails before
        // `finish` therefore leaves the cache empty and the next pass rebuilds
        // the authoritative index from SQLite.
        let cached = {
            let mut cache = ledger_index_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match cache.remove(&db_instance_id) {
                Some(entry) if entry.epoch == epoch => Some(entry),
                _ => None,
            }
        };
        let (metas, claimed_proxies) = match cached {
            Some(entry) => (entry.metas, entry.claimed_proxies),
            None => build_index_from_db(db)?,
        };
        Ok(Self {
            db,
            epoch_at_start: epoch,
            metas,
            claimed_proxies,
            loaded: HashMap::new(),
            loaded_prefixes: HashSet::new(),
            dirty_tools: HashSet::new(),
        })
    }

    /// Store the updated index back only when no invalidation happened while
    /// this pass was running; loaded states are intentionally dropped.
    pub(super) fn finish(self) {
        if current_epoch() != self.epoch_at_start {
            return;
        }
        let db_instance_id = self.db.instance_id();
        let mut cache = ledger_index_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.len() >= MAX_CACHED_DATABASES && !cache.contains_key(&db_instance_id) {
            if let Some(oldest) = cache.keys().next().copied() {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            db_instance_id,
            LedgerIndexCache {
                epoch: self.epoch_at_start,
                metas: self.metas,
                claimed_proxies: self.claimed_proxies,
            },
        );
    }

    /// Epoch captured when this pass opened the ledger.
    pub(super) fn epoch(&self) -> u64 {
        self.epoch_at_start
    }

    pub(super) fn meta(&self, source_id: &str) -> Option<&SourceMeta> {
        self.metas.get(source_id)
    }

    pub(super) fn has_source(&self, source_id: &str) -> bool {
        self.metas.contains_key(source_id)
    }

    pub(super) fn has_any_records_for_prefix(&self, prefix: &str, exclude_id: &str) -> bool {
        self.metas
            .iter()
            .any(|(id, meta)| id != exclude_id && id.starts_with(prefix) && meta.has_records)
    }

    pub(super) fn has_pending_for_prefix(&self, prefix: &str) -> bool {
        self.metas
            .iter()
            .any(|(id, meta)| id.starts_with(prefix) && meta.pending)
    }

    pub(super) fn claimed_proxies(&self) -> &HashMap<String, String> {
        &self.claimed_proxies
    }

    pub(super) fn claimed_proxies_mut(&mut self) -> &mut HashMap<String, String> {
        &mut self.claimed_proxies
    }

    /// Whether this pass committed a state row for the tool owning
    /// `tool_prefix` (`"claude"` or `"claude:"`).
    pub(super) fn is_tool_dirty(&self, tool_prefix: &str) -> bool {
        let tool = tool_prefix.strip_suffix(':').unwrap_or(tool_prefix);
        self.dirty_tools.contains(tool)
    }

    /// Load one state row, preferring a state already loaded or committed in
    /// this pass. A missing row is an empty default state.
    pub(super) fn load_one(&mut self, source_id: &str) -> Result<SourceState, String> {
        if let Some(state) = self.loaded.get(source_id) {
            return Ok(state.clone());
        }
        let Some(state) = load_single_state(self.db, source_id)? else {
            return Ok(SourceState::default());
        };
        self.metas
            .entry(source_id.to_string())
            .or_insert_with(|| SourceMeta::from_state(&state));
        self.loaded.insert(source_id.to_string(), state.clone());
        Ok(state)
    }

    /// Load every state row under `prefix` once per pass. Rows already updated
    /// in this pass are kept as-is.
    pub(super) fn load_prefix(&mut self, prefix: &str) -> Result<(), String> {
        if self.loaded_prefixes.contains(prefix) {
            return Ok(());
        }
        #[cfg(test)]
        update_cache_test_metrics(self.db.instance_id(), |metrics| {
            metrics.load_prefix_calls += 1;
        });
        let rows = self.db.with_conn(|conn| {
            let mut statement = conn
                .prepare("SELECT id, json(data) FROM usage_session_state WHERE id LIKE ?1")
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map(params![format!("{prefix}%")], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| error.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())
        })?;
        #[cfg(test)]
        let mut loaded_rows = 0u64;
        for (id, value) in rows {
            // `LIKE` treats `_` and `%` as wildcards; keep only exact prefixes.
            if !id.starts_with(prefix) {
                continue;
            }
            let state: SourceState = serde_json::from_str(&value)
                .map_err(|error| format!("Invalid session sync state: {error}"))?;
            self.metas
                .entry(id.clone())
                .or_insert_with(|| SourceMeta::from_state(&state));
            self.loaded.entry(id).or_insert(state);
            #[cfg(test)]
            {
                loaded_rows += 1;
            }
        }
        #[cfg(test)]
        update_cache_test_metrics(self.db.instance_id(), |metrics| {
            metrics.load_prefix_rows += loaded_rows;
        });
        self.loaded_prefixes.insert(prefix.to_string());
        Ok(())
    }

    pub(super) fn loaded_states(&self) -> &HashMap<String, SourceState> {
        &self.loaded
    }

    /// Record a state row that was just committed to SQLite: refresh its
    /// metadata, claims and dirty-tool marker, and keep it loaded for the rest
    /// of the pass.
    pub(super) fn record_committed(&mut self, source_id: &str, state: SourceState) {
        if let Some(previous) = self.loaded.get(source_id) {
            for (record_id, record) in &previous.records {
                if let Some(proxy_id) = &record.matched_proxy_id {
                    if self.claimed_proxies.get(proxy_id) == Some(record_id) {
                        self.claimed_proxies.remove(proxy_id);
                    }
                }
            }
        }
        for (record_id, record) in &state.records {
            if let Some(proxy_id) = &record.matched_proxy_id {
                self.claimed_proxies
                    .insert(proxy_id.clone(), record_id.clone());
            }
        }
        self.metas
            .insert(source_id.to_string(), SourceMeta::from_state(&state));
        self.loaded.insert(source_id.to_string(), state);
        if let Some(tool) = source_id.split(':').next() {
            self.dirty_tools.insert(tool.to_string());
        }
    }
}

/// Stream every state row once, keeping only metadata and claimed proxy ids.
fn build_index_from_db(
    db: &SqliteDbState,
) -> Result<(HashMap<String, SourceMeta>, HashMap<String, String>), String> {
    #[cfg(test)]
    update_cache_test_metrics(db.instance_id(), |metrics| {
        metrics.build_index_calls += 1;
    });
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare("SELECT id, json(data) FROM usage_session_state")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| error.to_string())?;
        let mut metas = HashMap::new();
        let mut claimed_proxies = HashMap::new();
        for row in rows {
            let (id, value) = row.map_err(|error| error.to_string())?;
            let state: SourceState = serde_json::from_str(&value)
                .map_err(|error| format!("Invalid session sync state: {error}"))?;
            for (record_id, record) in &state.records {
                if let Some(proxy_id) = &record.matched_proxy_id {
                    claimed_proxies.insert(proxy_id.clone(), record_id.clone());
                }
            }
            metas.insert(id, SourceMeta::from_state(&state));
        }
        Ok((metas, claimed_proxies))
    })
}

/// Signature of one cost-reconciliation gate check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CostGateSignature {
    pub epoch: u64,
    pub prices_hash: [u8; 32],
    pub reader_binding: Option<(String, String)>,
    pub db_cost_fingerprint: String,
    pub files_and_relevant_hash: [u8; 32],
}

static COST_RECONCILIATION_GATE: OnceLock<Mutex<HashMap<(u64, String), CostGateSignature>>> =
    OnceLock::new();

pub(super) fn cost_reconciliation_gate_matches(
    db_instance_id: u64,
    cli_key: &str,
    signature: &CostGateSignature,
) -> bool {
    if signature.epoch != current_epoch() {
        return false;
    }
    let gate = COST_RECONCILIATION_GATE.get_or_init(|| Mutex::new(HashMap::new()));
    let guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get(&(db_instance_id, cli_key.to_string())) == Some(signature)
}

pub(super) fn record_cost_reconciliation_gate(
    db_instance_id: u64,
    cli_key: &str,
    signature: CostGateSignature,
) {
    if signature.epoch != current_epoch() {
        return;
    }
    let gate = COST_RECONCILIATION_GATE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert((db_instance_id, cli_key.to_string()), signature);
}

/// Forget a tool's gate so the next sync retries the full reconciliation after
/// a failure or a partially failed import.
pub(super) fn clear_cost_reconciliation_gate(db_instance_id: u64, cli_key: &str) {
    if let Some(gate) = COST_RECONCILIATION_GATE.get() {
        gate.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(db_instance_id, cli_key.to_string()));
    }
}

/// On-disk stamp of a SQLite database plus its `-wal` sidecar. WAL updates can
/// leave the main file untouched, so both are part of the identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SqliteFileStamp {
    pub db_modified_nanos: u64,
    pub db_size: u64,
    pub wal_exists: bool,
    pub wal_modified_nanos: u64,
    pub wal_size: u64,
}

pub(super) fn sqlite_file_stamp(path: &Path) -> Result<SqliteFileStamp, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = fs::metadata(Path::new(&wal_os)).ok();
    Ok(SqliteFileStamp {
        db_modified_nanos: modified_nanos(&metadata),
        db_size: metadata.len(),
        wal_exists: wal.is_some(),
        wal_modified_nanos: wal.as_ref().map(modified_nanos).unwrap_or(0),
        wal_size: wal.as_ref().map(|meta| meta.len()).unwrap_or(0),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExternalDbGateEntry {
    epoch: u64,
    parser_revision: u32,
    stamp: SqliteFileStamp,
    extra_hash: Option<[u8; 32]>,
}

static EXTERNAL_DB_STAMP_GATE: OnceLock<Mutex<HashMap<(u64, String), ExternalDbGateEntry>>> =
    OnceLock::new();

pub(super) fn external_db_stamp_matches(
    db_instance_id: u64,
    gate_key: &str,
    parser_revision: u32,
    stamp: SqliteFileStamp,
    extra_hash: Option<[u8; 32]>,
) -> bool {
    let epoch = current_epoch();
    let gate = EXTERNAL_DB_STAMP_GATE.get_or_init(|| Mutex::new(HashMap::new()));
    let guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get(&(db_instance_id, gate_key.to_string())) == Some(&ExternalDbGateEntry {
        epoch,
        parser_revision,
        stamp,
        extra_hash,
    })
}

/// Record the stamp of a successful external-database scan for `pass_epoch`
/// (the epoch captured when the pass opened its [`LazyLedger`]). A pass whose
/// epoch was invalidated mid-flight (e.g. by a backup restore) must not leave a
/// gate entry behind, matching [`record_cost_reconciliation_gate`].
pub(super) fn record_external_db_stamp(
    db_instance_id: u64,
    pass_epoch: u64,
    gate_key: &str,
    parser_revision: u32,
    stamp: SqliteFileStamp,
    extra_hash: Option<[u8; 32]>,
) {
    if pass_epoch != current_epoch() {
        return;
    }
    let gate = EXTERNAL_DB_STAMP_GATE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(
        (db_instance_id, gate_key.to_string()),
        ExternalDbGateEntry {
            epoch: pass_epoch,
            parser_revision,
            stamp,
            extra_hash,
        },
    );
}

/// Hash helper for Hermes' price-sensitive gate input.
pub(super) fn combine_gate_hashes(base: [u8; 32], marker: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(base);
    digest.update(marker);
    digest.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_external_db_stamp_ignores_stale_pass_epochs() {
        let _hold = test_hold_cache_invalidations();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let stamp = SqliteFileStamp {
            db_modified_nanos: 1,
            db_size: 2,
            wal_exists: false,
            wal_modified_nanos: 0,
            wal_size: 0,
        };
        let ledger = LazyLedger::open(&db).unwrap();
        let pass_epoch = ledger.epoch();
        ledger.finish();

        record_external_db_stamp(
            db.instance_id(),
            pass_epoch.wrapping_sub(1),
            "test-key",
            1,
            stamp,
            None,
        );
        assert!(!external_db_stamp_matches(
            db.instance_id(),
            "test-key",
            1,
            stamp,
            None
        ));

        record_external_db_stamp(db.instance_id(), pass_epoch, "test-key", 1, stamp, None);
        assert!(external_db_stamp_matches(
            db.instance_id(),
            "test-key",
            1,
            stamp,
            None
        ));
    }
}
