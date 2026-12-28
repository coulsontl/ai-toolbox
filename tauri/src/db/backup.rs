use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

use super::health;

const AUTO_VACUUM_MIN_FREELIST_BYTES: u64 = 16 * 1024 * 1024;
const AUTO_VACUUM_MIN_FREELIST_RATIO_PCT: u64 = 25;
/// Pages reclaimed per batch. At the default 4 KiB page size that is at most
/// 2 MiB per locked statement.
pub const VACUUM_BATCH_PAGES: u32 = 512;

pub fn backup_to_path(conn: &Connection, backup_path: &Path) -> Result<(), String> {
    health::checkpoint_truncate(conn)?;
    conn.backup(rusqlite::MAIN_DB, backup_path, None)
        .map_err(|error| {
            format!(
                "Failed to create SQLite backup {}: {error}",
                backup_path.display()
            )
        })
}

pub fn backup_compact_to_path(conn: &Connection, backup_path: &Path) -> Result<(), String> {
    health::checkpoint_truncate(conn)?;
    match std::fs::remove_file(backup_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Failed to remove existing SQLite compact backup {}: {error}",
                backup_path.display()
            ));
        }
    }
    let backup_path_str = backup_path.to_str().ok_or_else(|| {
        format!(
            "SQLite compact backup path is not valid UTF-8: {}",
            backup_path.display()
        )
    })?;
    if let Err(error) = conn.execute("VACUUM INTO ?1", [backup_path_str]) {
        let _ = std::fs::remove_file(backup_path);
        return Err(format!(
            "Failed to create compact SQLite backup {}: {error}",
            backup_path.display()
        ));
    }
    Ok(())
}

pub fn vacuum(conn: &Connection) -> Result<(), String> {
    conn.execute_batch("VACUUM;")
        .map_err(|error| format!("Failed to vacuum SQLite database: {error}"))
}

/// Read the database's `auto_vacuum` mode (0 = NONE, 1 = FULL, 2 = INCREMENTAL).
pub fn auto_vacuum_mode(conn: &Connection) -> Result<u64, String> {
    read_pragma_u64(conn, "auto_vacuum")
}

/// Enable `INCREMENTAL` auto-vacuum on a brand-new/empty database.
///
/// This must run before the first write (`PRAGMA journal_mode = WAL` writes
/// page 1) and before any table is created; changing `auto_vacuum` on a
/// populated database is a no-op until a full `VACUUM` rebuild, which is not
/// done on the startup path. Returns whether the pragma was applied.
pub fn enable_incremental_auto_vacuum(conn: &Connection) -> Result<bool, String> {
    if auto_vacuum_mode(conn)? == 2 {
        return Ok(false);
    }
    if read_pragma_u64(conn, "page_count")? > 0 {
        return Ok(false);
    }
    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")
        .map_err(|error| format!("Failed to enable SQLite incremental auto-vacuum: {error}"))?;
    Ok(true)
}

/// Reclaim free pages in bounded batches of [`VACUUM_BATCH_PAGES`] pages.
///
/// Each batch locks `connection`, drains the `PRAGMA incremental_vacuum(512)`
/// statement to completion (it yields one row per reclaimed page; stepping it
/// only once would reclaim a single page), then releases the lock before
/// calling `between_batches` so queued business reads/writes can interleave.
/// The number of batches is bounded by the freelist size observed when the
/// pass starts so concurrent deletions cannot keep maintenance running
/// indefinitely; if interrupted, the next pass resumes from the remaining
/// freelist.
pub fn incremental_vacuum_in_batches(
    connection: &Mutex<Connection>,
    mut between_batches: impl FnMut(),
) -> Result<(), String> {
    let pages: u32 = {
        let conn = lock_connection(connection)?;
        conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .map_err(|error| format!("Failed to read SQLite freelist_count: {error}"))?
    };
    let sql = format!("PRAGMA incremental_vacuum({VACUUM_BATCH_PAGES})");
    for batch in 0..pages.div_ceil(VACUUM_BATCH_PAGES) {
        if batch > 0 {
            between_batches();
        }
        let conn = lock_connection(connection)?;
        let mut statement = conn
            .prepare(&sql)
            .map_err(|error| format!("Failed to prepare SQLite incremental vacuum: {error}"))?;
        let mut rows = statement
            .query([])
            .map_err(|error| format!("Failed to run SQLite incremental vacuum: {error}"))?;
        let mut reclaimed = 0u32;
        while rows
            .next()
            .map_err(|error| format!("Failed to step SQLite incremental vacuum: {error}"))?
            .is_some()
        {
            reclaimed += 1;
        }
        drop(rows);
        drop(statement);
        drop(conn);
        if reclaimed < VACUUM_BATCH_PAGES {
            break;
        }
    }
    Ok(())
}

fn lock_connection(
    connection: &Mutex<Connection>,
) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
    connection
        .lock()
        .map_err(|_| "SQLite connection mutex is poisoned".to_string())
}

pub fn vacuum_if_bloated(conn: &Connection) -> Result<Option<(u64, u64)>, String> {
    vacuum_if_bloated_with_thresholds(
        conn,
        AUTO_VACUUM_MIN_FREELIST_BYTES,
        AUTO_VACUUM_MIN_FREELIST_RATIO_PCT,
    )
}

pub fn vacuum_if_bloated_with_thresholds(
    conn: &Connection,
    min_freelist_bytes: u64,
    min_freelist_ratio_pct: u64,
) -> Result<Option<(u64, u64)>, String> {
    let Some(stats) = bloated_page_stats(conn, min_freelist_bytes, min_freelist_ratio_pct)? else {
        return Ok(None);
    };
    let total_bytes = stats.page_count.saturating_mul(stats.page_size);
    vacuum(conn)?;
    health::checkpoint_truncate(conn)?;
    let after_bytes = read_pragma_u64(conn, "page_count")?.saturating_mul(stats.page_size);
    Ok(Some((total_bytes, after_bytes)))
}

/// For a populated legacy database whose `auto_vacuum` is not `INCREMENTAL`:
/// when its freelist crosses the bloat thresholds, rebuild it once with
/// `VACUUM` and switch it to `INCREMENTAL` so later passes can reclaim pages
/// in small batches. Returns `(before_bytes, after_bytes)` when a rebuild ran.
pub fn rebuild_if_bloated_with_incremental_auto_vacuum(
    conn: &Connection,
) -> Result<Option<(u64, u64)>, String> {
    rebuild_if_bloated_with_incremental_auto_vacuum_with_thresholds(
        conn,
        AUTO_VACUUM_MIN_FREELIST_BYTES,
        AUTO_VACUUM_MIN_FREELIST_RATIO_PCT,
    )
}

pub fn rebuild_if_bloated_with_incremental_auto_vacuum_with_thresholds(
    conn: &Connection,
    min_freelist_bytes: u64,
    min_freelist_ratio_pct: u64,
) -> Result<Option<(u64, u64)>, String> {
    if auto_vacuum_mode(conn)? == 2 {
        return Ok(None);
    }
    let Some(stats) = bloated_page_stats(conn, min_freelist_bytes, min_freelist_ratio_pct)? else {
        return Ok(None);
    };
    let total_bytes = stats.page_count.saturating_mul(stats.page_size);
    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")
        .map_err(|error| format!("Failed to enable SQLite incremental auto-vacuum: {error}"))?;
    vacuum(conn)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| format!("Failed to restore SQLite foreign_keys after vacuum: {error}"))?;
    health::checkpoint_truncate(conn)?;
    let after_bytes = read_pragma_u64(conn, "page_count")?.saturating_mul(stats.page_size);
    Ok(Some((total_bytes, after_bytes)))
}

struct BloatedPageStats {
    page_size: u64,
    page_count: u64,
}

fn bloated_page_stats(
    conn: &Connection,
    min_freelist_bytes: u64,
    min_freelist_ratio_pct: u64,
) -> Result<Option<BloatedPageStats>, String> {
    let page_size = read_pragma_u64(conn, "page_size")?;
    let page_count = read_pragma_u64(conn, "page_count")?;
    let freelist_count = read_pragma_u64(conn, "freelist_count")?;
    let freelist_bytes = freelist_count.saturating_mul(page_size);

    if page_count == 0
        || freelist_count == 0
        || freelist_bytes < min_freelist_bytes
        || freelist_count.saturating_mul(100) < page_count.saturating_mul(min_freelist_ratio_pct)
    {
        return Ok(None);
    }
    Ok(Some(BloatedPageStats {
        page_size,
        page_count,
    }))
}

fn read_pragma_u64(conn: &Connection, pragma: &str) -> Result<u64, String> {
    let sql = format!("PRAGMA {pragma}");
    let value: i64 = conn
        .query_row(&sql, [], |row| row.get(0))
        .map_err(|error| format!("Failed to read SQLite {pragma}: {error}"))?;
    Ok(u64::try_from(value).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const TEST_BLOB_SIZE: usize = 32 * 1024;

    fn create_bloated_test_db(db_path: &Path) -> Connection {
        let conn = Connection::open(db_path).expect("open temp sqlite db");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE payload (id INTEGER PRIMARY KEY, data BLOB NOT NULL);",
        )
        .expect("initialize temp db schema");
        let payload = vec![42u8; TEST_BLOB_SIZE];
        {
            let mut insert = conn
                .prepare("INSERT INTO payload (data) VALUES (?1)")
                .expect("prepare insert");
            for _ in 0..128 {
                insert.execute([&payload]).expect("insert payload");
            }
        }
        conn.execute("DELETE FROM payload WHERE id > 1", [])
            .expect("delete rows to create freelist");
        health::checkpoint_truncate(&conn).expect("checkpoint temp db");
        assert!(
            read_pragma_u64(&conn, "freelist_count").expect("read freelist") > 0,
            "test db must contain freelist pages"
        );
        conn
    }

    #[test]
    fn backup_compact_to_path_omits_freelist_pages_and_preserves_data() {
        let temp_dir = tempdir().expect("temp dir");
        let source_path = temp_dir.path().join("source.db");
        let backup_path = temp_dir.path().join("compact 备份.db");
        let wal_sidecar = temp_dir.path().join("compact 备份.db-wal");
        let shm_sidecar = temp_dir.path().join("compact 备份.db-shm");
        let conn = create_bloated_test_db(&source_path);

        let source_size = std::fs::metadata(&source_path)
            .expect("source metadata")
            .len();
        std::fs::write(&backup_path, b"stale backup").expect("seed stale backup file");

        backup_compact_to_path(&conn, &backup_path).expect("create compact backup");
        assert!(!wal_sidecar.exists(), "compact backup must not leave -wal");
        assert!(!shm_sidecar.exists(), "compact backup must not leave -shm");

        let backup_size = std::fs::metadata(&backup_path)
            .expect("backup metadata")
            .len();
        assert!(
            backup_size < source_size / 2,
            "compact backup ({backup_size}) should be much smaller than bloated source ({source_size})"
        );

        let backup_conn = Connection::open(&backup_path).expect("open compact backup");
        assert_eq!(
            read_pragma_u64(&backup_conn, "freelist_count").expect("read backup freelist"),
            0
        );
        let (row_count, data_len): (i64, i64) = backup_conn
            .query_row(
                "SELECT COUNT(*), MAX(length(data)) FROM payload",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read compact backup rows");
        assert_eq!(row_count, 1);
        assert_eq!(data_len as usize, TEST_BLOB_SIZE);
        drop(backup_conn);
        assert!(!wal_sidecar.exists(), "compact backup must not leave -wal");
        assert!(!shm_sidecar.exists(), "compact backup must not leave -shm");
    }

    #[test]
    fn vacuum_if_bloated_with_thresholds_skips_below_and_reclaims_above() {
        let temp_dir = tempdir().expect("temp dir");
        let source_path = temp_dir.path().join("state.db");
        let conn = create_bloated_test_db(&source_path);

        let initial_freelist =
            read_pragma_u64(&conn, "freelist_count").expect("read initial freelist");
        let page_size = read_pragma_u64(&conn, "page_size").expect("read page size");
        let page_count = read_pragma_u64(&conn, "page_count").expect("read page count");
        assert!(initial_freelist > 0);
        assert!(
            initial_freelist.saturating_mul(page_size) >= 1024,
            "test setup must satisfy min bytes threshold"
        );
        assert!(
            initial_freelist < page_count,
            "test setup must fail 100% ratio threshold"
        );
        assert!(
            initial_freelist.saturating_mul(100) >= page_count.saturating_mul(10),
            "test setup must satisfy 10% ratio threshold"
        );

        // Bytes threshold satisfied, ratio threshold not satisfied.
        let skipped_ratio = vacuum_if_bloated_with_thresholds(&conn, 1024, 100)
            .expect("evaluate ratio-skipped thresholds");
        assert_eq!(skipped_ratio, None);
        assert_eq!(
            read_pragma_u64(&conn, "freelist_count").expect("read freelist after skip"),
            initial_freelist
        );

        // Ratio threshold satisfied, bytes threshold not satisfied.
        let skipped_bytes = vacuum_if_bloated_with_thresholds(&conn, u64::MAX, 10)
            .expect("evaluate byte-skipped thresholds");
        assert_eq!(skipped_bytes, None);
        assert_eq!(
            read_pragma_u64(&conn, "freelist_count").expect("read freelist after skip"),
            initial_freelist
        );

        let before_bytes = page_count * page_size;
        let reclaimed =
            vacuum_if_bloated_with_thresholds(&conn, 1024, 10).expect("evaluate low thresholds");
        let (reported_before, reported_after) = reclaimed.expect("vacuum should trigger");

        assert_eq!(reported_before, before_bytes);
        assert!(
            reported_after < reported_before,
            "vacuum should shrink database ({reported_before} -> {reported_after})"
        );
        assert_eq!(
            read_pragma_u64(&conn, "freelist_count").expect("read freelist after vacuum"),
            0
        );
        assert_eq!(
            vacuum_if_bloated_with_thresholds(&conn, 0, 0)
                .expect("evaluate zero-freelist thresholds"),
            None
        );
        let row_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM payload", [], |row| row.get(0))
            .expect("count rows after vacuum");
        assert_eq!(row_count, 1);
    }

    fn create_incremental_vacuum_fixture(
    ) -> (tempfile::TempDir, std::path::PathBuf, Mutex<Connection>) {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("vacuum.db");
        let conn = Connection::open(&db_path).expect("open temp db");
        conn.execute_batch(
            "PRAGMA page_size = 4096;
             PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             CREATE TABLE bulk (payload BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2400)
             INSERT INTO bulk SELECT zeroblob(4096) FROM n;
             DELETE FROM bulk WHERE rowid > 1000;",
        )
        .expect("fill and partially clear bulk table");
        (temp_dir, db_path, Mutex::new(conn))
    }

    fn freelist_count(conn: &Connection) -> u32 {
        conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .expect("read freelist_count")
    }

    #[test]
    fn incremental_vacuum_reclaims_entire_freelist_in_batches_and_hands_off_lock() {
        let (_temp_dir, db_path, shared) = create_incremental_vacuum_fixture();
        let observer = Connection::open(&db_path).expect("open observer connection");
        let initial = freelist_count(&observer);
        assert!(
            initial > 2 * VACUUM_BATCH_PAGES,
            "fixture must need multiple batches, got {initial}"
        );
        let mut previous = initial;
        let mut handoffs = 0;

        incremental_vacuum_in_batches(&shared, || {
            handoffs += 1;
            let conn = shared
                .try_lock()
                .expect("connection lock must be released between batches");
            let remaining = freelist_count(&conn);
            assert_eq!(previous - remaining, VACUUM_BATCH_PAGES);
            assert_eq!(
                freelist_count(&observer),
                remaining,
                "each batch must be committed"
            );
            previous = remaining;
        })
        .expect("incremental vacuum");

        assert!(handoffs > 0, "expected at least one lock handoff");
        assert_eq!(freelist_count(&observer), 0);
        let kept: u32 = observer
            .query_row("SELECT count(*) FROM bulk", [], |row| row.get(0))
            .expect("count kept rows");
        assert_eq!(kept, 1000);
    }

    #[test]
    fn incremental_vacuum_limits_each_pass_and_resumes_after_reopen() {
        let (_temp_dir, db_path, shared) = create_incremental_vacuum_fixture();
        let mut deleted = false;
        incremental_vacuum_in_batches(&shared, || {
            if deleted {
                return;
            }
            deleted = true;
            let conn = shared
                .try_lock()
                .expect("writes must interleave between batches");
            conn.execute("DELETE FROM bulk", [])
                .expect("delete remaining rows between batches");
        })
        .expect("first pass");
        drop(shared);

        let reopened = Connection::open(&db_path).expect("reopen vacuum db");
        assert!(
            freelist_count(&reopened) > 0,
            "pass must be bounded by the initial freelist"
        );
        let shared = Mutex::new(reopened);
        incremental_vacuum_in_batches(&shared, || {}).expect("second pass");
        assert_eq!(freelist_count(&shared.lock().expect("lock reopened")), 0);
    }

    #[test]
    fn incremental_vacuum_is_noop_without_freelist_or_incremental_mode() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("empty-freelist.db");
        let conn = Connection::open(&db_path).expect("open temp db");
        conn.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             CREATE TABLE bulk (payload BLOB);
             INSERT INTO bulk VALUES (zeroblob(4096));",
        )
        .expect("create non-fragmented db");
        let shared = Mutex::new(conn);
        let mut handoff_called = false;
        incremental_vacuum_in_batches(&shared, || {
            handoff_called = true;
        })
        .expect("empty freelist pass");
        assert!(!handoff_called, "no batches when freelist is empty");
        assert_eq!(freelist_count(&shared.lock().expect("lock db")), 0);

        // Legacy NONE mode: incremental_vacuum yields no rows, so the pass
        // stops after one no-op batch and leaves the freelist untouched.
        let legacy_path = temp_dir.path().join("legacy.db");
        let legacy = Connection::open(&legacy_path).expect("open legacy db");
        legacy
            .execute_batch(
                "CREATE TABLE bulk (payload BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 64)
                 INSERT INTO bulk SELECT zeroblob(4096) FROM n;
                 DELETE FROM bulk;",
            )
            .expect("create legacy fragmented db");
        let legacy_shared = Mutex::new(legacy);
        let mut legacy_handoff_called = false;
        incremental_vacuum_in_batches(&legacy_shared, || {
            legacy_handoff_called = true;
        })
        .expect("legacy noop pass");
        assert!(
            !legacy_handoff_called,
            "single no-op batch must not hand off again"
        );
        assert!(freelist_count(&legacy_shared.lock().expect("lock legacy db")) > 0);
    }

    #[test]
    fn enables_incremental_auto_vacuum_only_for_empty_databases() {
        let temp_dir = tempdir().expect("temp dir");
        let new_path = temp_dir.path().join("new.db");
        let new_conn = Connection::open(&new_path).expect("open new db");
        assert!(enable_incremental_auto_vacuum(&new_conn).expect("enable auto_vacuum"));
        assert_eq!(auto_vacuum_mode(&new_conn).expect("read mode"), 2);
        assert!(!enable_incremental_auto_vacuum(&new_conn).expect("already enabled"));
        new_conn
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (x INTEGER);")
            .expect("populate new db");
        drop(new_conn);

        let legacy_path = temp_dir.path().join("legacy.db");
        let legacy_conn = Connection::open(&legacy_path).expect("open legacy db");
        legacy_conn
            .execute_batch("CREATE TABLE t (x INTEGER);")
            .expect("populate legacy db");
        assert!(
            !enable_incremental_auto_vacuum(&legacy_conn).expect("legacy db untouched"),
            "populated database needs a VACUUM rebuild first"
        );
        assert_eq!(auto_vacuum_mode(&legacy_conn).expect("read legacy mode"), 0);
    }

    #[test]
    fn legacy_bloated_database_rebuild_switches_to_incremental() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("legacy-bloated.db");
        let conn = Connection::open(&db_path).expect("open legacy db");
        conn.execute_batch(
            "CREATE TABLE bulk (payload BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
             INSERT INTO bulk SELECT zeroblob(32768) FROM n;
             DELETE FROM bulk;",
        )
        .expect("create bloated legacy db");
        assert!(read_pragma_u64(&conn, "freelist_count").expect("read freelist") > 0);

        let rebuilt =
            rebuild_if_bloated_with_incremental_auto_vacuum_with_thresholds(&conn, 1024, 10)
                .expect("rebuild legacy db");
        assert!(rebuilt.is_some(), "bloated legacy db should rebuild");
        assert_eq!(auto_vacuum_mode(&conn).expect("read mode"), 2);
        assert_eq!(
            read_pragma_u64(&conn, "freelist_count").expect("read freelist after rebuild"),
            0
        );
        let foreign_keys: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read foreign_keys");
        assert_eq!(foreign_keys, 1);
    }

    #[test]
    fn sqlite_db_state_hands_off_connection_between_batches() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("state-vacuum.db");
        let state = crate::db::SqliteDbState::open(db_path).expect("open state db");
        assert_eq!(
            state.with_conn(auto_vacuum_mode).expect("read auto_vacuum"),
            2,
            "new file database must enable incremental auto-vacuum"
        );
        state
            .with_conn(|conn| {
                conn.execute_batch(
                    "CREATE TABLE bulk (payload BLOB);
                     WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1600)
                     INSERT INTO bulk SELECT zeroblob(4096) FROM n;
                     DELETE FROM bulk;",
                )
                .map_err(|error| error.to_string())
            })
            .expect("create fragmented table");
        let initial = state
            .with_conn(|conn| Ok(freelist_count(conn)))
            .expect("read initial freelist");
        assert!(initial > VACUUM_BATCH_PAGES);

        let mut handoffs = 0;
        state
            .incremental_vacuum_in_batches(|| {
                handoffs += 1;
                // Reading through the state from another thread would time out
                // if a batch still held the connection lock.
                let state_for_check = state.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let remaining = state_for_check
                        .with_conn(|conn| Ok(freelist_count(conn)))
                        .map_err(|error| error.to_string());
                    let _ = tx.send(remaining);
                });
                let remaining = rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("connection lock must be released between batches")
                    .expect("read freelist between batches");
                assert!(remaining < initial);
            })
            .expect("incremental vacuum via state");
        assert!(handoffs > 0);
        assert_eq!(
            state
                .with_conn(|conn| Ok(freelist_count(conn)))
                .expect("read final freelist"),
            0
        );
    }
}
