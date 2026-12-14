use std::path::Path;

use rusqlite::Connection;

use super::health;

const AUTO_VACUUM_MIN_FREELIST_BYTES: u64 = 16 * 1024 * 1024;
const AUTO_VACUUM_MIN_FREELIST_RATIO_PCT: u64 = 25;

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
    let page_size = read_pragma_u64(conn, "page_size")?;
    let page_count = read_pragma_u64(conn, "page_count")?;
    let freelist_count = read_pragma_u64(conn, "freelist_count")?;
    let total_bytes = page_count.saturating_mul(page_size);
    let freelist_bytes = freelist_count.saturating_mul(page_size);

    if page_count == 0
        || freelist_count == 0
        || freelist_bytes < min_freelist_bytes
        || freelist_count.saturating_mul(100) < page_count.saturating_mul(min_freelist_ratio_pct)
    {
        return Ok(None);
    }

    vacuum(conn)?;
    health::checkpoint_truncate(conn)?;
    let after_page_count = read_pragma_u64(conn, "page_count")?;
    let after_bytes = after_page_count.saturating_mul(page_size);
    Ok(Some((total_bytes, after_bytes)))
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
}
