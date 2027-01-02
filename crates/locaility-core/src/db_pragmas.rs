// crates/locaility-core/src/db_pragmas.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unified lean SQLite pragma settings, incremental auto-vacuum promotion, and
//! bounded compaction/WAL checkpoint helpers for `locaility.db` and `queue.db`.

use rusqlite::Connection;

/// Summary returned after an incremental vacuum and WAL checkpoint pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactionStats {
    pub pages_freed: i64,
    pub wal_frames_checkpointed: i64,
    pub auto_vacuum_mode: i64,
}

/// Apply lean read-write pragmas to `conn`:
/// - `auto_vacuum = INCREMENTAL` on newly created databases (`page_count <= 1`)
/// - `journal_mode = WAL` (verified; `"memory"` accepted for `:memory:` tests)
/// - `synchronous = NORMAL`
/// - `cache_size = -512` (`512 KiB` per connection instead of `2 MiB`)
/// - `mmap_size = 0`
/// - `temp_store = FILE` (prevents temporary B-tree sorts from bloating heap)
/// - `journal_size_limit = 524288` (`512 KiB` post-checkpoint WAL cap)
/// - `foreign_keys = ON`
/// - `busy_timeout = 5000`
pub fn apply_lean_pragmas(conn: &Connection) -> Result<(), String> {
    let page_count: i64 = conn
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap_or(0);
    let cur_auto_vac: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap_or(0);
    if page_count <= 1 && cur_auto_vac == 0 {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")
            .map_err(|e| format!("pragma auto_vacuum failed: {e}"))?;
    }
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(|e| format!("pragma journal_mode failed: {e}"))?;
    if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
        return Err(format!("journal_mode is {mode} after requesting wal"));
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -512;
         PRAGMA mmap_size = 0;
         PRAGMA temp_store = FILE;
         PRAGMA journal_size_limit = 524288;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| format!("pragma batch failed: {e}"))?;
    Ok(())
}

/// Apply lean read-only pragmas (`256 KiB` page cache, file temp store, zero mmap).
pub fn apply_readonly_pragmas(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 2000;
         PRAGMA cache_size = -256;
         PRAGMA mmap_size = 0;
         PRAGMA temp_store = FILE;",
    )
    .map_err(|e| format!("readonly pragma failed: {e}"))
}

/// Promote a legacy `auto_vacuum != INCREMENTAL (2)` database to `INCREMENTAL`
/// via `VACUUM` so subsequent `incremental_compact` passes shrink the file on disk.
pub fn promote_incremental_vacuum(conn: &Connection) -> Result<(), String> {
    let mode: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .map_err(|e| format!("query auto_vacuum failed: {e}"))?;
    if mode != 2 {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
            .map_err(|e| format!("promote incremental auto_vacuum failed: {e}"))?;
    }
    Ok(())
}

/// Reclaim up to `max_pages` (`0` = all free pages) via `incremental_vacuum`
/// and checkpoint the WAL (`TRUNCATE` when `truncate_wal` is true, else `PASSIVE`).
pub fn incremental_compact(
    conn: &Connection,
    max_pages: u32,
    truncate_wal: bool,
) -> Result<CompactionStats, String> {
    let before_pages: i64 = conn
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap_or(0);
    let auto_vacuum_mode: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap_or(0);
    if auto_vacuum_mode == 2 {
        let sql = if max_pages == 0 {
            "PRAGMA incremental_vacuum".to_string()
        } else {
            format!("PRAGMA incremental_vacuum({max_pages})")
        };
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("prepare incremental_vacuum failed: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("incremental_vacuum query failed: {e}"))?;
        // SQLite's incremental_vacuum frees one page per sqlite3_step(SQLITE_ROW);
        // drain until SQLITE_DONE so all requested pages are reclaimed.
        while rows
            .next()
            .map_err(|e| format!("incremental_vacuum step failed: {e}"))?
            .is_some()
        {}
    }
    let ckpt_mode = if truncate_wal { "TRUNCATE" } else { "PASSIVE" };
    let wal_frames_checkpointed = conn
        .query_row(&format!("PRAGMA wal_checkpoint({ckpt_mode})"), [], |r| {
            Ok(r.get::<_, i64>(2).unwrap_or(0))
        })
        .unwrap_or(0)
        .max(0);
    let after_pages: i64 = conn
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap_or(before_pages);
    Ok(CompactionStats {
        pages_freed: (before_pages - after_pages).max(0),
        wal_frames_checkpointed,
        auto_vacuum_mode,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::{params, Connection, OpenFlags};

    use super::{
        apply_lean_pragmas, apply_readonly_pragmas, incremental_compact, promote_incremental_vacuum,
    };

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_db_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "locaility-db-pragmas-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp db dir");
        dir
    }

    #[test]
    fn fresh_db_enables_incremental_auto_vacuum_and_caps_cache_and_wal() {
        let dir = temp_db_dir("fresh");
        let conn = Connection::open(dir.join("locaility.db")).unwrap();
        apply_lean_pragmas(&conn).unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, payload BLOB);")
            .unwrap();
        let auto_vac: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        let cache_sz: i64 = conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap();
        let wal_lim: i64 = conn
            .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
            .unwrap();
        let temp_st: i64 = conn
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap();
        assert_eq!(auto_vac, 2, "expected INCREMENTAL auto_vacuum (2)");
        assert_eq!(cache_sz, -512, "expected 512 KiB page cache cap");
        assert_eq!(wal_lim, 524_288, "expected 512 KiB WAL size limit");
        assert_eq!(temp_st, 1, "expected temp_store = FILE (1)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_compact_shrinks_file_on_disk_after_bulk_delete() {
        let dir = temp_db_dir("shrink");
        let db_path = dir.join("locaility.db");
        let conn = Connection::open(&db_path).unwrap();
        apply_lean_pragmas(&conn).unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, payload BLOB);")
            .unwrap();
        let blob = vec![0xABu8; 4096];
        for i in 0..400 {
            conn.execute(
                "INSERT INTO t (id, payload) VALUES (?1, ?2)",
                params![i, &blob],
            )
            .unwrap();
        }
        let _ = incremental_compact(&conn, 0, true).unwrap();
        let peak_bytes = std::fs::metadata(&db_path).unwrap().len();
        assert!(
            peak_bytes > 1_000_000,
            "expected >1 MB before delete, got {peak_bytes}"
        );

        conn.execute("DELETE FROM t", []).unwrap();
        let stats = incremental_compact(&conn, 500, true).unwrap();
        assert!(
            stats.pages_freed > 200,
            "expected freed pages, got {stats:?}"
        );
        let shrunk_bytes = std::fs::metadata(&db_path).unwrap().len();
        assert!(
            shrunk_bytes * 2 < peak_bytes,
            "expected >50% file shrink on disk: {peak_bytes} -> {shrunk_bytes}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_incremental_vacuum_converts_legacy_none_db_and_readonly_caps_cache() {
        let dir = temp_db_dir("legacy");
        let db_path = dir.join("legacy.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE legacy (id INTEGER PRIMARY KEY, txt TEXT);
                 INSERT INTO legacy (txt) VALUES ('hello');",
            )
            .unwrap();
            let before: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                .unwrap();
            assert_eq!(before, 0);
            promote_incremental_vacuum(&conn).unwrap();
            let after: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                .unwrap();
            assert_eq!(after, 2);
        }
        let ro = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        apply_readonly_pragmas(&ro).unwrap();
        let ro_cache: i64 = ro.query_row("PRAGMA cache_size", [], |r| r.get(0)).unwrap();
        assert_eq!(ro_cache, -256);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
