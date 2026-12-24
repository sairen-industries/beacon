//! Bucketed series and uptime counts come straight from stored probes.
//!
//! Rationale (rows 4.1, 4.2): 30 days of 30-second probes is ~86,000 rows
//! per metric, far more than a browser should page through, so the store
//! summarises them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{OutcomeCounts, Store};
use beacon_core::testing::FakeStore;
use chrono::{DateTime, Duration as Chrono, TimeZone, Utc};

fn key(metric: &str) -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "p", metric)
}

fn t0() -> DateTime<Utc> {
    // A multiple of 3600, so bucket boundaries are easy to reason about.
    Utc.timestamp_opt(1_700_002_800, 0).unwrap()
}

async fn probe(
    store: &SqliteStore,
    metric: &str,
    at: DateTime<Utc>,
    outcome: Outcome,
    x: Option<f64>,
) {
    store
        .record(&ProbeResult {
            key: key(metric),
            at,
            outcome,
            latency: None,
            samples: x.map(|v| vec![("x".to_string(), v)]).unwrap_or_default(),
        })
        .await
        .unwrap();
}

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

#[tokio::test]
async fn series_buckets_align_to_the_epoch_and_skip_empty_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    // Bucket [t0, t0+300): 10, 20. Bucket [t0+600, t0+900): 40. Nothing in between.
    probe(&store, "m", t0(), up(), Some(10.0)).await;
    probe(&store, "m", t0() + Chrono::seconds(299), up(), Some(20.0)).await;
    probe(&store, "m", t0() + Chrono::seconds(600), up(), Some(40.0)).await;
    // A probe with no `x` sample and another sample name do not count.
    probe(&store, "m", t0() + Chrono::seconds(10), up(), None).await;
    store
        .record(&ProbeResult {
            key: key("m"),
            at: t0() + Chrono::seconds(20),
            outcome: up(),
            latency: None,
            samples: vec![("y".to_string(), 1000.0)],
        })
        .await
        .unwrap();
    let pts = store
        .series(&key("m"), "x", t0() - Chrono::hours(1), 300)
        .await
        .unwrap();
    assert_eq!(pts.len(), 2, "{pts:?}");
    assert_eq!(
        (pts[0].at, pts[0].min, pts[0].avg, pts[0].max, pts[0].count),
        (t0(), 10.0, 15.0, 20.0, 2)
    );
    assert_eq!(
        (pts[1].at, pts[1].count, pts[1].avg),
        (t0() + Chrono::seconds(600), 1, 40.0)
    );
}

#[tokio::test]
async fn series_respects_since_and_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    probe(&store, "m", t0() - Chrono::hours(2), up(), Some(1.0)).await;
    probe(&store, "m", t0(), up(), Some(2.0)).await;
    probe(&store, "other", t0(), up(), Some(99.0)).await;
    let pts = store
        .series(&key("m"), "x", t0() - Chrono::minutes(30), 300)
        .await
        .unwrap();
    assert_eq!(pts.len(), 1);
    assert_eq!(pts[0].avg, 2.0);
}

#[tokio::test]
async fn series_refuses_a_bucket_width_that_is_not_positive() {
    // Integer division by zero is NULL in SQLite (every reading folded into
    // one timeless bucket) and a panic in `FakeStore`; both must refuse.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    probe(&store, "m", t0(), up(), Some(1.0)).await;
    let fake = FakeStore::new();
    fake.record(&ProbeResult {
        key: key("m"),
        at: t0(),
        outcome: up(),
        latency: None,
        samples: vec![("x".to_string(), 1.0)],
    })
    .await
    .unwrap();
    let since = t0() - Chrono::hours(1);
    for width in [0, -300] {
        assert!(
            store.series(&key("m"), "x", since, width).await.is_err(),
            "SqliteStore accepted bucket width {width}"
        );
        assert!(
            fake.series(&key("m"), "x", since, width).await.is_err(),
            "FakeStore accepted bucket width {width}"
        );
    }
}

#[tokio::test]
async fn uptime_counts_degraded_as_up_and_never_counts_beacon_faults() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let now = t0();
    let h = |n: i64| now - Chrono::hours(n);
    probe(&store, "m", h(1), up(), None).await;
    probe(
        &store,
        "m",
        h(2),
        Outcome::Degraded {
            status: 200,
            reason: None,
        },
        None,
    )
    .await;
    probe(
        &store,
        "m",
        h(3),
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
        None,
    )
    .await;
    probe(
        &store,
        "m",
        h(4),
        Outcome::Unmeasured {
            reason: "beacon fault".into(),
        },
        None,
    )
    .await;
    probe(
        &store,
        "m",
        h(5),
        Outcome::Skipped {
            reason: "no response".into(),
        },
        None,
    )
    .await;
    probe(
        &store,
        "m",
        h(48),
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
        None,
    )
    .await; // week only
    probe(&store, "m", h(24 * 20), up(), None).await; // month only
    let rows = store.uptime(now).await.unwrap();
    let r = rows.iter().find(|r| r.key == key("m")).unwrap();
    assert_eq!(
        r.day,
        OutcomeCounts {
            up: 1,
            degraded: 1,
            down: 1
        }
    );
    assert_eq!(
        r.week,
        OutcomeCounts {
            up: 1,
            degraded: 1,
            down: 2
        }
    );
    assert_eq!(
        r.month,
        OutcomeCounts {
            up: 2,
            degraded: 1,
            down: 2
        }
    );
}

#[tokio::test]
async fn a_metric_whose_probes_were_all_unmeasured_has_zero_counted_not_zero_percent() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    for i in 1..10 {
        probe(
            &store,
            "m",
            t0() - Chrono::hours(i),
            Outcome::Unmeasured {
                reason: "beacon fault".into(),
            },
            None,
        )
        .await;
    }
    let rows = store.uptime(t0()).await.unwrap();
    let r = rows.iter().find(|r| r.key == key("m"));
    // Either the key is absent or every window is all zeros: "no data", never 0% up.
    if let Some(r) = r {
        assert_eq!(
            (r.day, r.week, r.month),
            (
                OutcomeCounts::default(),
                OutcomeCounts::default(),
                OutcomeCounts::default()
            )
        );
    }
}

#[tokio::test]
async fn thirty_days_of_samples_bucket_in_under_half_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let start = t0() - Chrono::days(30);
    for i in 0..90_000i64 {
        probe(
            &store,
            "m",
            start + Chrono::seconds(i * 29),
            up(),
            Some((i % 100) as f64),
        )
        .await;
    }
    let begun = std::time::Instant::now();
    let pts = store.series(&key("m"), "x", start, 14_400).await.unwrap();
    let took = begun.elapsed();
    assert!(!pts.is_empty());
    assert!(
        took < Duration::from_millis(500),
        "series over ~90k rows took {took:?}"
    );
    let begun = std::time::Instant::now();
    store.uptime(t0()).await.unwrap();
    assert!(
        begun.elapsed() < Duration::from_millis(500),
        "uptime took {:?}",
        begun.elapsed()
    );
}
