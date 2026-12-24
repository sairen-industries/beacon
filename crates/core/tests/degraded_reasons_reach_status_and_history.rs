//! A Degraded probe's reason reaches the status view and history.
//!
//! Rationale: `Outcome::Degraded` carried no reason, so a Degraded metric
//! read `last_reason: null` and its card could not say which disk, device
//! or certificate crossed the line. The reason is stored in the probe row's
//! existing `reason` column and read back as text, like a Down reason.
//! Both stores are exercised: the fake one other tests lean on must agree
//! with SQLite.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{HealthState, Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::Utc;
use serde_json::Value;

const REASON: &str = "/var is 88.0% full";

async fn check(store: Arc<dyn Store>, which: &str) {
    let key = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");
    // /api/status lists a metric once it has a state row, as the scheduler
    // saves one beside every probe.
    let mut state = TargetState::unknown(Utc::now());
    state.state = HealthState::Degraded;
    store.save_state(&key, &state).await.unwrap();
    store
        .record(&ProbeResult {
            key: key.clone(),
            at: Utc::now(),
            outcome: Outcome::Degraded {
                status: 0,
                reason: Some(REASON.to_string()),
            },
            latency: Some(Duration::from_millis(30)),
            samples: Vec::new(),
        })
        .await
        .unwrap();

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    let app = test_router_with(store, vec![sample_target()], plugins, None);

    let status: Value = test_get(&app, "/api/status").await.json();
    let uptime = status[0]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == "uptime")
        .unwrap();
    assert_eq!(uptime["last_outcome"], "degraded", "{which}: {uptime}");
    assert_eq!(uptime["last_reason"], REASON, "{which}: {uptime}");

    let history: Value = test_get(
        &app,
        "/api/targets/api/history?plugin=web-vitals&metric=uptime",
    )
    .await
    .json();
    assert_eq!(history[0]["reason"], REASON, "{which}: {history}");
}

#[tokio::test]
async fn a_degraded_reason_reaches_status_and_history_in_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    check(store, "sqlite").await;
}

#[tokio::test]
async fn a_degraded_reason_reaches_status_and_history_in_the_fake_store() {
    check(Arc::new(FakeStore::new()), "fake").await;
}
