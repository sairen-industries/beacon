//! `status()` and `history()` keep their shape when each becomes one query.
//!
//! Rationale: both reads used to fetch rows and then run one sample query
//! per row, so a dashboard with many targets cost one round trip per key.
//! Folding a joined result back into rows is where a one-query version goes
//! wrong: a probe's samples leak into its neighbour, an older probe's samples
//! ride along with the latest, or a key without a probe vanishes from the
//! join. These tests pin each row's samples to its own probe. The one change
//! a caller can see is that `history` samples now come back sorted by name,
//! as `status` samples already did.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{Store, StoreError};
use chrono::{DateTime, TimeZone, Utc};

fn key(target: &str) -> TargetKey {
    TargetKey::new(TargetId(target.into()), "web-vitals", "uptime")
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 24, 12, 0, 0).unwrap()
}

fn at(offset_secs: i64) -> DateTime<Utc> {
    t0() + chrono::Duration::seconds(offset_secs)
}

fn probe(key: &TargetKey, at: DateTime<Utc>, samples: &[(&str, f64)]) -> ProbeResult {
    ProbeResult {
        key: key.clone(),
        at,
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(30)),
        samples: samples
            .iter()
            .map(|(n, v)| ((*n).to_string(), *v))
            .collect(),
    }
}

fn samples(pairs: &[(&str, f64)]) -> Vec<(String, f64)> {
    pairs.iter().map(|(n, v)| ((*n).to_string(), *v)).collect()
}

fn sqlite() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    (dir, store)
}

#[tokio::test]
async fn history_samples_come_back_sorted_by_name() {
    let (_dir, store) = sqlite();
    let k = key("shop");
    store
        .record(&probe(
            &k,
            at(0),
            &[("zeta", 1.0), ("alpha", 2.0), ("mid", 3.0)],
        ))
        .await
        .unwrap();

    let rows = store.history(&k, 10, None).await.unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].samples,
        samples(&[("alpha", 2.0), ("mid", 3.0), ("zeta", 1.0)])
    );
}

#[tokio::test]
async fn status_folds_every_sample_of_the_latest_probe_only() {
    let (_dir, store) = sqlite();
    let a = key("a");
    let b = key("b");
    store
        .record(&probe(&a, at(0), &[("x", 1.0)]))
        .await
        .unwrap();
    store
        .record(&probe(&a, at(10), &[("a", 1.0), ("b", 2.0)]))
        .await
        .unwrap();
    // Saved B first: the rows must still come back ordered by key.
    store
        .save_state(&b, &TargetState::unknown(t0()))
        .await
        .unwrap();
    store
        .save_state(&a, &TargetState::unknown(t0()))
        .await
        .unwrap();

    let rows = store.status().await.unwrap();

    assert_eq!(rows.len(), 2, "one row per key, samples folded: {rows:?}");
    assert_eq!(rows[0].target_id, TargetId("a".into()));
    assert_eq!(rows[0].last_samples, samples(&[("a", 1.0), ("b", 2.0)]));
    assert_eq!(rows[0].last_probe_at, Some(at(10)));
    assert_eq!(rows[1].target_id, TargetId("b".into()));
    assert_eq!(rows[1].last_probe_at, None);
    assert!(rows[1].last_samples.is_empty());
}

#[tokio::test]
async fn history_pages_keep_each_probes_own_samples() {
    let (_dir, store) = sqlite();
    let k = key("shop");
    store
        .record(&probe(&k, at(0), &[("p0", 0.0)]))
        .await
        .unwrap();
    store
        .record(&probe(&k, at(10), &[("p1a", 1.0), ("p1b", 1.5)]))
        .await
        .unwrap();
    store.record(&probe(&k, at(20), &[])).await.unwrap();
    store
        .record(&probe(&k, at(30), &[("p3", 3.0)]))
        .await
        .unwrap();

    let first = store.history(&k, 2, None).await.unwrap();
    assert_eq!(
        first.iter().map(|r| r.at).collect::<Vec<_>>(),
        vec![at(30), at(20)]
    );
    assert_eq!(first[0].samples, samples(&[("p3", 3.0)]));
    assert!(first[1].samples.is_empty(), "sampleless probe: {first:?}");

    let second = store.history(&k, 2, Some(first[1].at)).await.unwrap();
    assert_eq!(
        second.iter().map(|r| r.at).collect::<Vec<_>>(),
        vec![at(10), at(0)]
    );
    assert_eq!(second[0].samples, samples(&[("p1a", 1.0), ("p1b", 1.5)]));
    assert_eq!(second[1].samples, samples(&[("p0", 0.0)]));
}

#[tokio::test]
async fn an_unreadable_status_sample_is_a_query_error_for_its_key() {
    // A sample that cannot be read is a problem with that key's data, not
    // with opening the database: the log must send the operator there.
    let (dir, store) = sqlite();
    let k = key("shop");
    store
        .record(&probe(&k, at(0), &[("x", 1.0)]))
        .await
        .unwrap();
    store
        .save_state(&k, &TargetState::unknown(t0()))
        .await
        .unwrap();
    // REAL affinity cannot convert 'oops', so it is stored as TEXT and the
    // read of the sample's value fails.
    rusqlite::Connection::open(dir.path().join("s.db"))
        .unwrap()
        .execute("UPDATE probe_samples SET value = 'oops'", [])
        .unwrap();

    let err = store.status().await.unwrap_err();

    assert!(
        matches!(&err, StoreError::Query(key, _) if *key == k.to_string()),
        "expected a query error naming {k}, got: {err}"
    );
}
