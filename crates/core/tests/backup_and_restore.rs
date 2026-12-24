//! Backup and restore keep an operator's history safe (row 7.8).
//!
//! Rationale: a backup is only worth having if it holds exactly the
//! committed rows, never overwrites anything, and restores to a database
//! BEACON opens. A restore is only safe if it refuses a bad file and a
//! running daemon before touching the live database, and keeps what it
//! replaces. Every case runs against real files in a temporary directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::backup::{
    backup, backup_racing_for_test, restore, restore_after_swap_for_test, BackupError, DaemonLock,
};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{TimeZone, Utc};
use rusqlite::Connection;

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "uptime")
}

/// Open a `SqliteStore` at `path`, record `n` probes for one key, close it.
async fn seed(path: &Path, n: i64) {
    let store = SqliteStore::open(path).unwrap();
    for i in 0..n {
        store
            .record(&ProbeResult {
                key: key(),
                at: Utc::now() - chrono::Duration::seconds(n - i),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(40)),
                samples: vec![],
            })
            .await
            .unwrap();
    }
    drop(store);
}

fn rows(path: &Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM probe_results", [], |r| r.get(0))
        .unwrap()
}

/// `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// File names in `dir` that contain `needle`.
fn names_containing(dir: &Path, needle: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(needle))
        .collect()
}

#[tokio::test]
async fn a_backup_taken_during_a_write_restores_the_committed_rows() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let bak = dir.path().join("b.db");
    seed(&live, 5).await;

    let writer = Connection::open(&live).unwrap();
    writer
        .execute_batch(
            "BEGIN IMMEDIATE;
             INSERT INTO probe_results (target_id, plugin_id, metric_id, at, outcome)
                 VALUES ('shop', 'web-vitals', 'uptime', 0, 'up');",
        )
        .unwrap();

    let size = backup(&live, &bak).unwrap();
    assert!(size > 0, "a backup of a seeded database has bytes");
    assert_eq!(rows(&bak), 5, "the uncommitted write is not in the backup");
    writer.execute_batch("COMMIT;").unwrap();
    drop(writer);

    let fresh = dir.path().join("fresh").join("beacon.db");
    restore(&fresh, &bak, Utc::now()).unwrap();
    drop(SqliteStore::open(&fresh).unwrap());
    assert_eq!(rows(&fresh), 5);
}

#[test]
fn a_backup_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    drop(Connection::open(&live).unwrap());
    let dest = dir.path().join("b.db");
    std::fs::write(&dest, b"keep").unwrap();

    let err = backup(&live, &dest).unwrap_err();
    assert!(
        matches!(&err, BackupError::DestinationExists(p) if p == &dest),
        "got {err:?}"
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep");
}

#[tokio::test]
async fn a_backup_never_deletes_a_file_created_while_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    seed(&live, 1).await;
    let dest = dir.path().join("b.db");

    // Another process creates `dest` after the backup checked it was free.
    let err = backup_racing_for_test(&live, &dest, || {
        std::fs::write(&dest, b"theirs").unwrap();
    })
    .unwrap_err();
    assert_eq!(
        std::fs::read(&dest).ok().as_deref(),
        Some(&b"theirs"[..]),
        "the backup removed a file it did not create"
    );
    assert!(
        matches!(&err, BackupError::DestinationExists(p) if p == &dest),
        "got {err:?}"
    );
}

#[test]
fn a_backup_of_a_missing_database_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let dest = dir.path().join("b.db");

    let err = backup(&live, &dest).unwrap_err();
    assert!(
        matches!(&err, BackupError::NoDatabase(p) if p == &live),
        "got {err:?}"
    );
    assert!(!live.exists(), "backup created the database it was reading");
    assert!(!dest.exists());
}

#[tokio::test]
async fn a_backup_into_a_missing_directory_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    seed(&live, 1).await;
    let dest = dir.path().join("nope").join("b.db");

    let err = backup(&live, &dest).unwrap_err();
    assert!(matches!(err, BackupError::Io { .. }), "got {err:?}");
    // A clear error names where it tried to write.
    assert!(
        err.to_string().contains(&*dest.to_string_lossy()),
        "the error does not name the destination: {err}"
    );
    assert!(!dir.path().join("nope").exists());
}

#[tokio::test]
async fn a_restore_refuses_a_file_that_is_not_a_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    seed(&live, 2).await;
    let before = std::fs::read(&live).unwrap();
    let src = dir.path().join("hello.db");
    std::fs::write(&src, b"hello").unwrap();

    let err = restore(&live, &src, Utc::now()).map(|_| ()).unwrap_err();
    assert!(
        matches!(&err, BackupError::NotBeacon(p) if p == &src),
        "got {err:?}"
    );
    assert_eq!(std::fs::read(&live).unwrap(), before);
    assert!(!with_suffix(&live, ".restoring").exists());
}

#[test]
fn a_restore_refuses_a_non_beacon_database() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let src = dir.path().join("foo.db");
    Connection::open(&src)
        .unwrap()
        .execute_batch("CREATE TABLE foo(x);")
        .unwrap();

    let err = restore(&live, &src, Utc::now()).map(|_| ()).unwrap_err();
    assert!(
        matches!(&err, BackupError::NotBeacon(p) if p == &src),
        "got {err:?}"
    );
    assert!(!live.exists());
}

#[tokio::test]
async fn a_restore_refuses_a_newer_schema() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let src = dir.path().join("b.db");
    seed(&src, 1).await;
    Connection::open(&src)
        .unwrap()
        .pragma_update(None, "user_version", CURRENT_VERSION + 1)
        .unwrap();

    let err = restore(&live, &src, Utc::now()).map(|_| ()).unwrap_err();
    assert!(
        matches!(err, BackupError::Newer(v) if v == CURRENT_VERSION + 1),
        "got {err:?}"
    );
    assert!(!live.exists());
}

#[tokio::test]
async fn a_restore_accepts_an_older_schema() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let src = dir.path().join("v6.db");
    {
        let conn = Connection::open(&src).unwrap();
        for sql in [
            SCHEMA_V1,
            MIGRATE_V1_TO_V2,
            MIGRATE_V2_TO_V3,
            MIGRATE_V3_TO_V4,
            MIGRATE_V4_TO_V5,
            MIGRATE_V5_TO_V6,
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
    }

    restore(&live, &src, Utc::now()).unwrap();
    drop(SqliteStore::open(&live).unwrap());
    let version: i64 = Connection::open(&live)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
}

#[tokio::test]
async fn a_restore_refuses_while_the_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let bak = dir.path().join("b.db");
    seed(&live, 1).await;
    seed(&bak, 3).await;
    let before = std::fs::read(&live).unwrap();
    let held = DaemonLock::acquire(&live).unwrap();

    let err = restore(&live, &bak, Utc::now()).map(|_| ()).unwrap_err();
    assert!(
        matches!(&err, BackupError::Locked(p) if p == &live),
        "got {err:?}"
    );
    assert_eq!(std::fs::read(&live).unwrap(), before);
    assert!(!with_suffix(&live, ".restoring").exists());
    assert_eq!(
        names_containing(dir.path(), ".pre-restore-"),
        Vec::<String>::new()
    );
    drop(held);
}

#[tokio::test]
async fn a_restore_keeps_what_it_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    let bak = dir.path().join("b.db");
    seed(&live, 1).await;
    let old_db = std::fs::read(&live).unwrap();
    let wal = with_suffix(&live, "-wal");
    let shm = with_suffix(&live, "-shm");
    std::fs::write(&wal, b"w").unwrap();
    std::fs::write(&shm, b"s").unwrap();
    seed(&bak, 3).await;

    let now = Utc.with_ymd_and_hms(2026, 9, 25, 10, 15, 0).unwrap();
    let restored = restore(&live, &bak, now).unwrap();

    let stamp = ".pre-restore-20260925T101500Z";
    let expected = vec![
        with_suffix(&live, stamp),
        with_suffix(&wal, stamp),
        with_suffix(&shm, stamp),
    ];
    assert_eq!(restored.kept, expected);
    assert_eq!(std::fs::read(&expected[0]).unwrap(), old_db);
    assert_eq!(std::fs::read(&expected[1]).unwrap(), b"w");
    assert_eq!(std::fs::read(&expected[2]).unwrap(), b"s");
    assert!(
        !wal.exists(),
        "the old -wal would be replayed into the backup"
    );
    assert!(!shm.exists());
    assert!(!with_suffix(&live, ".restoring").exists());
    assert_eq!(rows(&live), 3);
}

#[tokio::test]
async fn a_restore_into_a_missing_directory_creates_it() {
    let dir = tempfile::tempdir().unwrap();
    let bak = dir.path().join("b.db");
    seed(&bak, 4).await;
    let live = dir.path().join("new").join("sub").join("beacon.db");

    let restored = restore(&live, &bak, Utc::now()).unwrap();
    assert!(restored.kept.is_empty(), "nothing existed to keep");
    assert_eq!(rows(&live), 4);
}

#[test]
fn a_second_lock_on_one_database_fails() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("beacon.db");

    let first = DaemonLock::acquire(&db).unwrap();
    let second = DaemonLock::acquire(&db);
    assert!(
        matches!(&second, Err(BackupError::Locked(p)) if p == &db),
        "a second lock on one database was granted"
    );
    drop(second);
    drop(first);
    DaemonLock::acquire(&db).unwrap();
}

#[tokio::test]
async fn a_restore_installs_the_rows_its_backups_wal_holds() {
    // A copy of a live volume (`docker cp`) carries the database and its
    // `-wal`; committed rows can live only in the `-wal`. The restore checks
    // the pair through SQLite, so it must install the pair's rows, not the
    // bare main file.
    let dir = tempfile::tempdir().unwrap();
    let running = dir.path().join("running.db");
    let store = SqliteStore::open(&running).unwrap();
    for i in 0..3 {
        store
            .record(&ProbeResult {
                key: key(),
                at: Utc::now() - chrono::Duration::seconds(3 - i),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(40)),
                samples: vec![],
            })
            .await
            .unwrap();
    }
    let src = dir.path().join("copied.db");
    std::fs::copy(&running, &src).unwrap();
    std::fs::copy(with_suffix(&running, "-wal"), with_suffix(&src, "-wal")).unwrap();
    drop(store);

    let live = dir.path().join("new").join("beacon.db");
    restore(&live, &src, Utc::now()).unwrap();
    assert_eq!(rows(&live), 3, "the rows in the backup's -wal were lost");
    assert!(!with_suffix(&live, ".restoring").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_restore_whose_last_sync_fails_says_the_swap_is_done() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("data");
    let moved = dir.path().join("data-moved");
    let live = parent.join("beacon.db");
    let bak = dir.path().join("b.db");
    std::fs::create_dir(&parent).unwrap();
    seed(&live, 1).await;
    seed(&bak, 3).await;

    let now = Utc.with_ymd_and_hms(2026, 9, 25, 10, 15, 0).unwrap();
    // Moving the directory away makes opening it to fsync fail, for root
    // too, which a permission bit would not.
    let err = restore_after_swap_for_test(&live, &bak, now, || {
        std::fs::rename(&parent, &moved).unwrap();
    })
    .map(|_| ())
    .unwrap_err();
    std::fs::rename(&moved, &parent).unwrap();

    assert_eq!(rows(&live), 3, "the backup is not in place");
    let kept = with_suffix(&live, ".pre-restore-20260925T101500Z");
    assert!(kept.exists());
    let message = err.to_string();
    assert!(
        message.contains("in place") && message.contains(&*kept.to_string_lossy()),
        "the error does not say the swap finished and what it kept: {message}"
    );
}

/// `dir/<stem>` followed by a byte that is not UTF-8: a name Linux accepts
/// and SQLite, which takes `VACUUM INTO`'s target as text, cannot be given.
#[cfg(unix)]
fn not_utf8(dir: &Path, stem: &str) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;

    let mut name = stem.as_bytes().to_vec();
    name.push(0xff);
    dir.join(std::ffi::OsStr::from_bytes(&name))
}

#[cfg(unix)]
#[tokio::test]
async fn a_backup_to_a_path_that_is_not_utf8_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("beacon.db");
    seed(&live, 2).await;
    let dest = not_utf8(dir.path(), "b.db");

    // A lossy copy of the name would send the backup to another file and
    // report the empty one it claimed as a sound backup.
    let err = backup(&live, &dest).expect_err("a backup written elsewhere reported success");
    assert!(matches!(err, BackupError::Io { .. }), "got {err:?}");
    assert!(
        err.to_string().contains("UTF-8"),
        "the error does not say why the path was refused: {err}"
    );
    assert_eq!(names_containing(dir.path(), "b.db"), Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn a_restore_to_a_path_that_is_not_utf8_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let live = not_utf8(dir.path(), "live.db");
    let bak = dir.path().join("b.db");
    seed(&bak, 3).await;

    let err = restore(&live, &bak, Utc::now())
        .map(|_| ())
        .expect_err("a restore SQLite cannot stage succeeded");
    assert!(matches!(err, BackupError::Io { .. }), "got {err:?}");
    assert!(
        err.to_string().contains("UTF-8"),
        "the error does not say why the path was refused: {err}"
    );
    // Refused before the lock or the staged copy is created, under either
    // spelling of the name.
    assert_eq!(
        names_containing(dir.path(), "live.db"),
        Vec::<String>::new()
    );
}
