//! Store reads run on their own connections, so they never wait for a write.
//!
//! Rationale: every probe write, dashboard read and prune used to queue
//! behind one connection mutex, so a long write stalled the dashboard and
//! every other probe. SQLite's WAL mode lets readers run beside the writer;
//! these tests pin that the store actually uses it: a held writer does not
//! block `status()`, readers refuse writes (so a write routed to the read
//! path by mistake fails loudly), a read straight after a write sees it
//! although the two ran on different connections, more concurrent reads than
//! readers all complete, and every connection enforces foreign keys.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, TimeZone, Utc};

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "uptime")
}

fn probe(at: DateTime<Utc>) -> ProbeResult {
    ProbeResult {
        key: key(),
        at,
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(40)),
        samples: vec![("status_code".into(), 200.0)],
    }
}

fn open() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();
    (dir, store)
}

/// One probe and its state, so `status()` has exactly one row.
async fn seed(store: &SqliteStore) {
    let now = Utc::now();
    store.record(&probe(now)).await.unwrap();
    store
        .save_state(&key(), &TargetState::unknown(now))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_held_writer_does_not_block_reads() {
    let (_dir, store) = open();
    seed(&store).await;

    let hold = store.hold_writer_for_test();
    let rows = tokio::time::timeout(Duration::from_secs(2), store.status())
        .await
        .expect("status() waited for the writer");
    assert_eq!(rows.unwrap().len(), 1);
    drop(hold);
}

#[tokio::test]
async fn readers_refuse_writes() {
    let (_dir, store) = open();
    seed(&store).await;

    let err = store
        .execute_on_reader_for_test("DELETE FROM probe_results")
        .await;
    assert!(err.is_err(), "a reader accepted a write");
}

// Positive controls: these pass against the single-connection store by
// design, and pin that the pool keeps what it already gave.

#[tokio::test]
async fn a_read_after_a_write_sees_it() {
    let (_dir, store) = open();
    let t = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
    store
        .save_state(&key(), &TargetState::unknown(t))
        .await
        .unwrap();

    for i in 0..100 {
        let at = t + chrono::Duration::seconds(i);
        store.record(&probe(at)).await.unwrap();
        let rows = store.status().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].last_probe_at,
            Some(at),
            "status() after write {i} did not see it"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_reads_than_readers_all_complete() {
    let (_dir, store) = open();
    seed(&store).await;
    let store = Arc::new(store);

    let all = async {
        let mut reads = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let store = Arc::clone(&store);
            reads.spawn(async move { store.status().await });
        }
        let mut done = 0;
        while let Some(joined) = reads.join_next().await {
            let rows = joined.unwrap().expect("a read failed");
            assert_eq!(rows.len(), 1);
            done += 1;
        }
        done
    };
    let done = tokio::time::timeout(Duration::from_secs(5), all)
        .await
        .expect("16 concurrent reads did not all complete");
    assert_eq!(done, 16);
}

#[tokio::test]
async fn every_connection_enforces_foreign_keys() {
    let (_dir, store) = open();
    assert!(store.foreign_keys_enabled().await.unwrap());
}
