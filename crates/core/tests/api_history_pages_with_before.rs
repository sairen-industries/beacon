//! History pages backwards with `before`.
//!
//! Rationale: history returns only the newest `limit` rows, so without a
//! cursor everything older than the first page is unreachable. `before`
//! is that cursor: an RFC 3339 time, and only rows strictly older come
//! back. A malformed value is rejected rather than ignored, because an
//! ignored cursor silently repeats the first page.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde_json::Value;

const PATH: &str = "/api/targets/api/history?plugin=web-vitals&metric=uptime";

fn app(store: Arc<dyn Store>) -> axum::Router {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    test_router_with(store, vec![sample_target()], plugins, None)
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 24, 12, 0, 0).unwrap()
}

fn at(offset_secs: i64) -> DateTime<Utc> {
    t0() + chrono::Duration::seconds(offset_secs)
}

/// A store holding five uptime probes at t0, t0+10s, … t0+40s.
async fn five_probes() -> Arc<dyn Store> {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    for offset in [0, 10, 20, 30, 40] {
        store
            .record(&ProbeResult {
                key: TargetKey::new(TargetId("api".into()), "web-vitals", "uptime"),
                at: at(offset),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(30)),
                samples: vec![("latency_ms".into(), 30.0)],
            })
            .await
            .unwrap();
    }
    store
}

fn times(body: &Value) -> Vec<String> {
    body.as_array()
        .unwrap()
        .iter()
        .map(|row| row["at"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn before_returns_only_older_rows_newest_first() {
    let app = app(five_probes().await);

    let first = test_get(&app, &format!("{PATH}&limit=2")).await;
    assert_eq!(first.status(), 200, "{}", first.text());
    assert_eq!(
        times(&first.json()),
        vec![at(40).to_rfc3339(), at(30).to_rfc3339()],
        "the first page is the newest two rows"
    );

    let before = at(30).to_rfc3339_opts(SecondsFormat::Secs, true);
    let second = test_get(&app, &format!("{PATH}&limit=2&before={before}")).await;
    assert_eq!(second.status(), 200, "{}", second.text());
    assert_eq!(
        times(&second.json()),
        vec![at(20).to_rfc3339(), at(10).to_rfc3339()],
        "the next page is the two rows strictly older than before, newest first"
    );
}

/// SQLite stores `at` as whole seconds, so a cursor with a fractional
/// second must not be floored: a row at 12:00:30 is strictly older than
/// 12:00:30.5 and must come back. Flooring the cursor to 12:00:30 would
/// silently drop it, losing a row from the page.
#[tokio::test]
async fn a_fractional_second_before_keeps_the_older_row_in_that_second() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    for offset in [20, 30, 40] {
        store
            .record(&ProbeResult {
                key: TargetKey::new(TargetId("api".into()), "web-vitals", "uptime"),
                at: at(offset),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(30)),
                samples: vec![("latency_ms".into(), 30.0)],
            })
            .await
            .unwrap();
    }
    let app = app(store);

    let res = test_get(&app, &format!("{PATH}&before=2026-09-24T12:00:30.5Z")).await;
    assert_eq!(res.status(), 200, "{}", res.text());
    assert_eq!(
        times(&res.json()),
        vec![at(30).to_rfc3339(), at(20).to_rfc3339()],
        "the row at 12:00:30 is older than 12:00:30.5 and must not be dropped"
    );
}

#[tokio::test]
async fn a_malformed_before_is_a_400() {
    let res = test_get(
        &app(five_probes().await),
        &format!("{PATH}&before=yesterday"),
    )
    .await;
    assert_eq!(res.status(), 400, "{}", res.text());
    assert!(res.text().contains("RFC 3339"), "{}", res.text());
}
