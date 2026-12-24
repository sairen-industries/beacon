//! `/api/status` says why a metric was down or unmeasured and whether a
//! BEACON fault is open, and lists only the metrics that apply to a target.
//!
//! Rationale (rows 1.2, 1.3): the dashboard must show an unmeasured metric as
//! "not measured: reason", never in a site-state colour, and must not show a
//! TLS badge for a plain-http target nothing probes for TLS. Run against both
//! stores, since API tests prove nothing if the fake answers differently.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, Target, TargetId, TargetKey, TargetState,
};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{TimeZone, Utc};
use serde_json::Value;

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TwoMetricPlugin)]
}

fn key(metric: &str) -> TargetKey {
    TargetKey::new(TargetId("api".into()), "web-vitals", metric)
}

async fn seed(store: &Arc<dyn Store>, metric: &str, outcome: Outcome, fault_since: Option<i64>) {
    store
        .record(&ProbeResult {
            key: key(metric),
            at: Utc.timestamp_opt(1_700_000_100, 0).unwrap(),
            outcome,
            latency: None,
            samples: Vec::new(),
        })
        .await
        .unwrap();
    let mut state = TargetState::unknown(Utc.timestamp_opt(1_700_000_000, 0).unwrap());
    state.state = HealthState::Up;
    state.fault_since = fault_since.map(|s| Utc.timestamp_opt(s, 0).unwrap());
    store.save_state(&key(metric), &state).await.unwrap();
}

fn metric<'a>(status: &'a Value, name: &str) -> Option<&'a Value> {
    status[0]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == name)
}

async fn status(store: Arc<dyn Store>, target: Target) -> Value {
    test_get(
        &test_router_with(store, vec![target], plugins(), None),
        "/api/status",
    )
    .await
    .json()
}

async fn assert_unmeasured_and_down_reasons(store: Arc<dyn Store>) {
    seed(
        &store,
        "uptime",
        Outcome::Unmeasured {
            reason: "could not build the HTTP client: x".into(),
        },
        Some(1_700_000_090),
    )
    .await;
    seed(
        &store,
        "tls",
        Outcome::Down {
            reason: DownReason::Dns,
        },
        None,
    )
    .await;
    let body = status(store, sample_target()).await;

    let uptime = metric(&body, "uptime").expect("uptime listed");
    assert_eq!(uptime["last_outcome"], "unmeasured");
    assert_eq!(uptime["last_reason"], "could not build the HTTP client: x");
    assert_eq!(
        uptime["state"], "up",
        "the confirmed state is untouched and still reported"
    );
    assert_eq!(
        uptime["beacon_fault_since"],
        Utc.timestamp_opt(1_700_000_090, 0).unwrap().to_rfc3339()
    );

    let tls = metric(&body, "tls").expect("tls listed for an https target");
    assert_eq!(
        tls["last_reason"], "dns resolution failed",
        "a DownReason reads as prose, not JSON"
    );
    assert!(tls["beacon_fault_since"].is_null());
}

#[tokio::test]
async fn sqlite_reports_unmeasured_and_down_reasons() {
    let dir = tempfile::tempdir().unwrap();
    assert_unmeasured_and_down_reasons(Arc::new(
        SqliteStore::open(&dir.path().join("s.db")).unwrap(),
    ))
    .await;
}

#[tokio::test]
async fn the_fake_store_reports_the_same() {
    assert_unmeasured_and_down_reasons(Arc::new(FakeStore::new())).await;
}

#[tokio::test]
async fn a_plain_http_target_lists_no_tls_metric() {
    let mut target = sample_target();
    target.address =
        beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    let body = status(Arc::new(FakeStore::new()), target).await;
    let names: Vec<&str> = body[0]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["metric"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["uptime"]);
}

#[tokio::test]
async fn tls_history_for_a_plain_http_target_is_not_found() {
    let mut target = sample_target();
    target.address =
        beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    let app = test_router_with(Arc::new(FakeStore::new()), vec![target], plugins(), None);
    let res = test_get(
        &app,
        "/api/targets/api/history?plugin=web-vitals&metric=tls",
    )
    .await;
    assert_eq!(res.status(), 404, "{}", res.text());
    let ok = test_get(
        &app,
        "/api/targets/api/history?plugin=web-vitals&metric=uptime",
    )
    .await;
    assert_eq!(ok.status(), 200);
}
