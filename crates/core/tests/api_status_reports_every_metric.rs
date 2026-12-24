//! `/api/status` must report every registered metric for every target.
//!
//! Rationale: it was hardcoded to `web-vitals`/`uptime`, so TLS was probed,
//! recorded and alerted on but could never be read back. A metric with no
//! data yet must appear as `unknown`, not be omitted — omission is
//! indistinguishable from "not monitored".

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{HealthState, Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::Utc;
use serde_json::{json, Value};

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TwoMetricPlugin)]
}

/// `sample_target()`'s id is "api".
fn key(metric: &str) -> TargetKey {
    TargetKey::new(TargetId("api".into()), "web-vitals", metric)
}

async fn seed(
    store: &Arc<dyn Store>,
    metric: &str,
    state: HealthState,
    samples: Vec<(String, f64)>,
) {
    store
        .record(&ProbeResult {
            key: key(metric),
            at: Utc::now(),
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(42)),
            samples,
        })
        .await
        .unwrap();
    let mut s = TargetState::unknown(Utc::now());
    s.state = state;
    store.save_state(&key(metric), &s).await.unwrap();
}

async fn status_body(store: Arc<dyn Store>) -> Value {
    let app = test_router_with(store, vec![sample_target()], plugins(), None);
    let res = test_get(&app, "/api/status").await;
    assert_eq!(res.status(), 200);
    res.json()
}

#[tokio::test]
async fn every_registered_metric_is_listed_with_unknown_for_the_unprobed() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    seed(
        &store,
        "uptime",
        HealthState::Up,
        vec![("latency_ms".into(), 42.0)],
    )
    .await;

    let body = status_body(store).await;
    let metrics = body[0]["metrics"].as_array().expect("metrics array");

    assert_eq!(metrics.len(), 2, "uptime and tls both listed: {body}");
    assert_eq!(metrics[0]["plugin"], "web-vitals");
    assert_eq!(metrics[0]["metric"], "uptime");
    assert_eq!(metrics[0]["state"], "up");
    assert_eq!(metrics[0]["last_latency_ms"], 42);

    assert_eq!(metrics[1]["metric"], "tls");
    assert_eq!(metrics[1]["state"], "unknown");
    assert_eq!(metrics[1]["since"], Value::Null);
    assert_eq!(metrics[1]["last_probe_at"], Value::Null);
    assert_eq!(metrics[1]["samples"], json!({}));
}

#[tokio::test]
async fn latest_samples_are_reported_under_their_own_metric() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    seed(
        &store,
        "uptime",
        HealthState::Up,
        vec![("latency_ms".into(), 42.0)],
    )
    .await;
    seed(
        &store,
        "tls",
        HealthState::Degraded,
        vec![("days_remaining".into(), 11.0)],
    )
    .await;

    let body = status_body(store).await;
    let metrics = &body[0]["metrics"];

    assert_eq!(metrics[1]["state"], "degraded");
    assert_eq!(metrics[1]["samples"]["days_remaining"], json!(11.0));
    assert_eq!(
        metrics[0]["samples"],
        json!({ "latency_ms": 42.0 }),
        "no cross-metric bleed"
    );
}

#[tokio::test]
async fn a_row_for_an_unregistered_metric_is_dropped() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    seed(&store, "perf", HealthState::Up, vec![]).await;

    let body = status_body(store).await;
    let metrics = body[0]["metrics"].as_array().unwrap();

    assert_eq!(metrics.len(), 2, "{body}");
    assert!(metrics.iter().all(|m| m["metric"] != "perf"), "{body}");
}

#[tokio::test]
async fn status_entries_carry_no_target_level_state() {
    let body = status_body(Arc::new(FakeStore::new())).await;
    let entry = body[0].as_object().unwrap();

    for field in [
        "state",
        "since",
        "last_probe_at",
        "last_outcome",
        "last_latency_ms",
    ] {
        assert!(
            !entry.contains_key(field),
            "target-level `{field}` must be gone: {body}"
        );
    }
    assert_eq!(entry["name"], "api");
    assert_eq!(entry["interval"], "30s");
}

#[tokio::test]
async fn targets_entries_carry_config_only() {
    let app = test_router_with(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        plugins(),
        None,
    );
    let body: Value = test_get(&app, "/api/targets").await.json();
    let entry = body[0].as_object().unwrap();

    for field in [
        "state",
        "since",
        "last_probe_at",
        "last_outcome",
        "last_latency_ms",
        "metrics",
    ] {
        assert!(
            !entry.contains_key(field),
            "`{field}` does not belong in /api/targets: {body}"
        );
    }
    assert_eq!(entry["failure_threshold"], 3);
}
