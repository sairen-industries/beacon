//! `Store::status` must carry the samples of each key's *latest* probe.
//!
//! Rationale: the TLS metric view says "expires in 11 days" from this field.
//! If it read an older probe's samples, a renewed certificate would keep
//! showing its old expiry; if it carried samples forward from an older probe
//! when the latest recorded none, a failed check would keep showing a
//! healthy day count. Both are run against `SqliteStore` and `FakeStore`,
//! because API tests run against the fake and prove nothing if it answers
//! differently.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{DateTime, Utc};

fn tls_key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "tls")
}

fn tls_probe(at: DateTime<Utc>, samples: Vec<(String, f64)>) -> ProbeResult {
    ProbeResult {
        key: tls_key(),
        at,
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(40)),
        samples,
    }
}

fn sqlite() -> (tempfile::TempDir, Arc<dyn Store>) {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    (dir, store)
}

async fn assert_newer_probe_wins(store: Arc<dyn Store>) {
    let now = Utc::now();
    // Newer recorded FIRST: an implementation that picks the highest row id
    // instead of the latest `at` gets this wrong.
    store
        .record(&tls_probe(
            now - chrono::Duration::hours(1),
            vec![("days_remaining".into(), 11.0)],
        ))
        .await
        .unwrap();
    store
        .record(&tls_probe(
            now - chrono::Duration::hours(2),
            vec![("days_remaining".into(), 40.0)],
        ))
        .await
        .unwrap();
    store
        .save_state(&tls_key(), &TargetState::unknown(now))
        .await
        .unwrap();

    let rows = store.status().await.unwrap();
    let row = rows
        .iter()
        .find(|r| r.metric_id == "tls")
        .expect("tls row present");
    assert_eq!(row.last_samples, vec![("days_remaining".to_string(), 11.0)]);
}

async fn assert_latest_without_samples_is_empty(store: Arc<dyn Store>) {
    let now = Utc::now();
    store
        .record(&tls_probe(
            now - chrono::Duration::hours(2),
            vec![("days_remaining".into(), 40.0)],
        ))
        .await
        .unwrap();
    // The latest check failed to produce a reading.
    store
        .record(&tls_probe(now - chrono::Duration::hours(1), vec![]))
        .await
        .unwrap();
    store
        .save_state(&tls_key(), &TargetState::unknown(now))
        .await
        .unwrap();

    let rows = store.status().await.unwrap();
    let row = rows
        .iter()
        .find(|r| r.metric_id == "tls")
        .expect("tls row present");
    assert!(
        row.last_samples.is_empty(),
        "the latest probe recorded no samples, so none may be reported; got {:?}",
        row.last_samples
    );
}

#[tokio::test]
async fn sqlite_status_reports_the_newest_probes_samples() {
    let (_dir, store) = sqlite();
    assert_newer_probe_wins(store).await;
}

#[tokio::test]
async fn fake_status_reports_the_newest_probes_samples() {
    assert_newer_probe_wins(Arc::new(FakeStore::new())).await;
}

#[tokio::test]
async fn sqlite_status_never_carries_samples_forward() {
    let (_dir, store) = sqlite();
    assert_latest_without_samples_is_empty(store).await;
}

#[tokio::test]
async fn fake_status_never_carries_samples_forward() {
    assert_latest_without_samples_is_empty(Arc::new(FakeStore::new())).await;
}
