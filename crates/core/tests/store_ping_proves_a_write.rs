//! `Store::ping` proves the store can write, not only read.
//!
//! Rationale (row 7.5): readiness must fail when the store cannot write (a
//! full disk, a read-only filesystem). A read alone still passes then, so
//! the ping upserts one heartbeat row and must fail on the write half.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{PingError, Store};
use chrono::{TimeZone, Utc};

fn open() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    (dir, store)
}

#[tokio::test]
async fn a_ping_writes_the_heartbeat() {
    let (_dir, store) = open();
    let t1 = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    store.ping(t1).await.unwrap();
    assert_eq!(
        store.heartbeat_for_test().await.unwrap(),
        Some(1_700_000_000)
    );
    store
        .ping(t1 + chrono::Duration::seconds(30))
        .await
        .unwrap();
    assert_eq!(
        store.heartbeat_for_test().await.unwrap(),
        Some(1_700_000_030),
        "one row, overwritten"
    );
}

#[tokio::test]
async fn a_store_that_cannot_write_fails_ping_on_the_write() {
    let (_dir, store) = open();
    store.make_writer_read_only_for_test().await;
    let err = store.ping(Utc::now()).await.unwrap_err();
    assert!(matches!(err, PingError::Write(_)), "got {err:?}");
    // Reads still work, which is why ping must write.
    assert!(store.status().await.is_ok());
}
