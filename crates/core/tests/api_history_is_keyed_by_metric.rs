//! History must name the series it returns.
//!
//! Rationale: it was hardcoded to uptime, and it dropped samples entirely.
//! With several metrics per target, a history that guessed a default would
//! keep a hardcoded pair alive in core; one that returned every metric would
//! interleave unrelated series. Both parameters are required instead.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::Utc;
use serde_json::{json, Value};

fn app(store: Arc<dyn Store>) -> axum::Router {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    test_router_with(store, vec![sample_target()], plugins, None)
}

async fn record(store: &Arc<dyn Store>, metric: &str, samples: Vec<(String, f64)>) {
    store
        .record(&ProbeResult {
            key: TargetKey::new(TargetId("api".into()), "web-vitals", metric),
            at: Utc::now(),
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(30)),
            samples,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn missing_parameters_are_rejected() {
    let app = app(Arc::new(FakeStore::new()));
    for path in [
        "/api/targets/api/history",
        "/api/targets/api/history?plugin=web-vitals",
        "/api/targets/api/history?metric=tls",
    ] {
        let res = test_get(&app, path).await;
        assert_eq!(res.status(), 400, "{path} must be rejected");
        assert!(
            res.text().contains("plugin and metric"),
            "{path}: {}",
            res.text()
        );
    }
}

#[tokio::test]
async fn an_unregistered_metric_is_rejected() {
    let res = test_get(
        &app(Arc::new(FakeStore::new())),
        "/api/targets/api/history?plugin=web-vitals&metric=perf",
    )
    .await;
    assert_eq!(res.status(), 400);
    assert!(res.text().contains("web-vitals/perf"), "{}", res.text());
}

#[tokio::test]
async fn tls_history_returns_only_tls_rows_with_their_samples() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    record(&store, "uptime", vec![("latency_ms".into(), 30.0)]).await;
    record(&store, "tls", vec![("days_remaining".into(), 11.0)]).await;

    let res = test_get(
        &app(store),
        "/api/targets/api/history?plugin=web-vitals&metric=tls",
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let rows = body.as_array().unwrap();

    assert_eq!(rows.len(), 1, "only the tls series: {body}");
    assert_eq!(rows[0]["samples"], json!({ "days_remaining": 11.0 }));
}
