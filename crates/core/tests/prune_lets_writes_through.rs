//! The hourly prune deletes in batches and lets the writer go between them.
//!
//! Rationale: one `DELETE ... WHERE at < cutoff` over a large table held the
//! only writer for the whole delete, so every probe write queued behind the
//! prune. Deleting a bounded batch per transaction and releasing the writer
//! after each lets probe writes interleave. These tests pin that the writer
//! is free after every committed batch, that a count of old rows which is an
//! exact multiple of the batch still ends (with one empty batch) and removes
//! everything, and that batching keeps new rows and still cascades samples.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, Duration as ChronoDuration, Utc};

/// A retention of one day: the old probes (10 days ago) go, new ones stay.
const KEEP: Duration = Duration::from_secs(86_400);

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "uptime")
}

fn probe(at: DateTime<Utc>) -> ProbeResult {
    ProbeResult {
        key: key(),
        at,
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(40)),
        samples: vec![("status_code".into(), 200.0), ("latency_ms".into(), 40.0)],
    }
}

/// A store with `batch` rows per prune batch, seeded with `old` probes from
/// 10 days ago and `new` probes from now, each with two samples.
async fn seeded(dir: &tempfile::TempDir, batch: usize, old: usize, new: usize) -> Arc<SqliteStore> {
    let store = SqliteStore::open(&dir.path().join("b.db"))
        .unwrap()
        .with_prune_batch_for_test(batch);
    let then = Utc::now() - ChronoDuration::days(10);
    for i in 0..old {
        let at = then + ChronoDuration::seconds(i as i64);
        store.record(&probe(at)).await.unwrap();
    }
    let now = Utc::now();
    for i in 0..new {
        let at = now - ChronoDuration::seconds(i as i64);
        store.record(&probe(at)).await.unwrap();
    }
    Arc::new(store)
}

/// Record, after each committed batch, whether the writer was free.
fn watch_batches(store: &Arc<SqliteStore>) -> Arc<Mutex<Vec<bool>>> {
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (s, v) = (Arc::downgrade(store), Arc::clone(&seen));
    store.on_prune_batch_for_test(Arc::new(move || {
        let free = s.upgrade().is_some_and(|s| s.writer_is_free_for_test());
        v.lock().unwrap().push(free);
    }));
    seen
}

#[tokio::test]
async fn prune_releases_the_writer_between_batches() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(&dir, 10, 25, 3).await;
    let seen = watch_batches(&store);

    let removed = store.prune(KEEP).await.unwrap();
    assert_eq!(removed, 25);
    // Batches of 10, 10 and 5; the writer was free after each.
    assert_eq!(*seen.lock().unwrap(), vec![true, true, true]);
}

#[tokio::test]
async fn an_exact_multiple_of_the_batch_is_fully_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(&dir, 10, 20, 0).await;
    let seen = watch_batches(&store);

    let removed = store.prune(KEEP).await.unwrap();
    assert_eq!(removed, 20);
    assert_eq!(
        store.count_results(&key()).await.unwrap(),
        0,
        "old rows left"
    );
    // Batches of 10, 10 and an empty one that ends the loop.
    assert_eq!(
        seen.lock().unwrap().len(),
        3,
        "the prune did not run three batches"
    );
}

// Positive control: passes against the single-delete prune by design, and
// pins that batching keeps what it already gave.
#[tokio::test]
async fn prune_keeps_new_rows_and_cascades_samples() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(&dir, 10, 25, 3).await;

    store.prune(KEEP).await.unwrap();
    assert_eq!(store.count_results(&key()).await.unwrap(), 3);
    assert_eq!(store.count_samples().await.unwrap(), 6);
}
