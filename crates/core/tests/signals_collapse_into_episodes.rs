//! Repeated signals from one analyst collapse into an episode row, so one
//! unusual hour is one row, not 120.
//!
//! Rationale (row 3.9): the store is where live signals and the API meet,
//! so the collapse is proven there, against real SQLite.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Severity, Signal, TargetId};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{Duration as Chrono, Utc};

fn sig(analyst: &str, summary: &str) -> Signal {
    Signal {
        analyst_id: analyst.into(),
        severity: Severity::Info,
        summary: summary.into(),
        detail: None,
    }
}

#[tokio::test]
async fn repeats_within_the_gap_extend_one_episode_and_a_later_burst_opens_another() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("e.db")).unwrap();
    let id = TargetId("shop".into());
    let t0 = Utc::now() - Chrono::hours(2);
    for (min, words) in [(0, "one"), (5, "two"), (10, "three"), (30, "four")] {
        store
            .record_signal(&id, "p", &sig("a", words), t0 + Chrono::minutes(min))
            .await
            .unwrap();
    }
    let rows = store.signals(&id, 10).await.unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    // Newest first, by last_at.
    assert_eq!((rows[0].count, rows[0].summary.as_str()), (1, "four"));
    assert_eq!((rows[1].count, rows[1].summary.as_str()), (3, "three"));
    assert_eq!(rows[1].first_at.timestamp(), t0.timestamp());
    assert_eq!(
        rows[1].last_at.timestamp(),
        (t0 + Chrono::minutes(10)).timestamp()
    );
}

#[tokio::test]
async fn different_analysts_and_targets_never_share_an_episode() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("e.db")).unwrap();
    let now = Utc::now();
    store
        .record_signal(&TargetId("a".into()), "p", &sig("x", "s"), now)
        .await
        .unwrap();
    store
        .record_signal(&TargetId("a".into()), "p", &sig("y", "s"), now)
        .await
        .unwrap();
    store
        .record_signal(&TargetId("b".into()), "p", &sig("x", "s"), now)
        .await
        .unwrap();
    assert_eq!(
        store
            .signals(&TargetId("a".into()), 10)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store
            .signals(&TargetId("b".into()), 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn prune_keeps_an_episode_that_is_still_running() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("e.db")).unwrap();
    let id = TargetId("shop".into());
    let now = Utc::now();
    // Opened 3 days ago, last extended just now (every 10 minutes since).
    let mut t = now - Chrono::days(3);
    while t <= now {
        store
            .record_signal(&id, "p", &sig("a", "s"), t)
            .await
            .unwrap();
        t += Chrono::minutes(10);
    }
    store.prune(Duration::from_secs(86_400)).await.unwrap();
    let rows = store.signals(&id, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "a running episode must not be cut by prune");
}

#[tokio::test]
async fn the_api_reports_each_episode_span_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("e.db")).unwrap());
    let id = TargetId("api".into());
    let t0 = Utc::now() - Chrono::minutes(20);
    store
        .record_signal(&id, "p", &sig("a", "s"), t0)
        .await
        .unwrap();
    store
        .record_signal(&id, "p", &sig("a", "s"), t0 + Chrono::minutes(4))
        .await
        .unwrap();
    let app = test_router_with(
        store,
        vec![beacon_core::testing::sample_target()],
        vec![],
        None,
    );
    let body: serde_json::Value = test_get(&app, "/api/targets/api/signals").await.json();
    assert_eq!(body[0]["count"], 2, "{body}");
    let parse = |v: &serde_json::Value| {
        chrono::DateTime::parse_from_rfc3339(v.as_str().unwrap())
            .unwrap()
            .timestamp()
    };
    assert_eq!(parse(&body[0]["first_at"]), t0.timestamp(), "{body}");
    assert_eq!(
        parse(&body[0]["last_at"]),
        (t0 + Chrono::minutes(4)).timestamp(),
        "{body}"
    );
}

#[tokio::test]
async fn the_api_no_longer_reports_the_pre_episode_at_field() {
    let store: Arc<dyn Store> = Arc::new(beacon_core::testing::FakeStore::new());
    store
        .record_signal(&TargetId("api".into()), "p", &sig("a", "s"), Utc::now())
        .await
        .unwrap();
    let app = test_router_with(
        store,
        vec![beacon_core::testing::sample_target()],
        vec![],
        None,
    );
    let body: serde_json::Value = test_get(&app, "/api/targets/api/signals").await.json();
    assert!(
        body[0].get("at").is_none(),
        "episodes carry first_at/last_at; `at` was transitional: {body}"
    );
}
