//! A Down metric reads from its outage's first failing probe everywhere.
//!
//! Rationale: slice 14 made `/api/status`'s `since` for a Down metric the
//! outage's first failing probe (`outage_since`), not the probe that
//! confirmed it. The `/metrics` gauge and the incidents API's stored-state
//! fallback (a Down key with no recorded change) read the raw `since`, so
//! the same outage started at two different times depending on where it
//! was read. All three now read `StatusRow::entered`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{HealthState, TargetId, TargetKey, TargetState};
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{Duration, DurationRound, Utc};
use serde_json::Value;

#[tokio::test]
async fn status_metrics_and_incidents_agree_on_when_an_outage_began() {
    let now = Utc::now().duration_trunc(Duration::seconds(1)).unwrap();
    let first_failure = now - Duration::seconds(120);
    let confirmed = now - Duration::seconds(60);

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let key = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");
    let mut state = TargetState::unknown(confirmed);
    state.state = HealthState::Down;
    state.since = confirmed;
    state.outage_since = Some(first_failure);
    // No recorded change: the incidents API falls back to the stored state.
    store.save_state(&key, &state).await.unwrap();

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    let app = test_router_with(store, vec![sample_target()], plugins, None);

    // Control: /api/status already reads the first failing probe.
    let status: Value = test_get(&app, "/api/status").await.json();
    let uptime = status[0]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == "uptime")
        .unwrap();
    assert_eq!(
        uptime["since"].as_str().unwrap(),
        first_failure.to_rfc3339(),
        "{uptime}"
    );

    let metrics = test_get(&app, "/metrics").await.text();
    let gauge = metrics
        .lines()
        .find(|l| {
            l.starts_with("beacon_target_state_since_seconds{") && l.contains("metric=\"uptime\"")
        })
        .unwrap_or_else(|| panic!("no since gauge for uptime:\n{metrics}"));
    assert!(
        gauge.ends_with(&format!(" {}", first_failure.timestamp())),
        "the gauge must read the first failing probe ({}), not the confirmation ({}): {gauge}",
        first_failure.timestamp(),
        confirmed.timestamp()
    );

    let incidents: Value = test_get(&app, "/api/incidents?range=24h").await.json();
    let incident = incidents
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["metric"] == "uptime")
        .unwrap_or_else(|| panic!("no uptime incident: {incidents}"));
    assert_eq!(
        incident["started_at"].as_str().unwrap(),
        first_failure.to_rfc3339(),
        "{incident}"
    );
}
