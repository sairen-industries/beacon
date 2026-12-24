//! Advisory signals must have an output path.
//!
//! Rationale: analysts ran and recorded signals, but no route read them, so
//! the whole advisory layer was invisible. They are read per target and are
//! deliberately never folded into `/api/status`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Severity, Signal, TargetId, TargetKey};
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::Utc;
use serde_json::Value;

/// Record one signal `minutes_ago` minutes ago. Calls in one test are
/// spaced wider than `EPISODE_GAP`, so each one is its own episode row.
async fn signal(store: &Arc<dyn Store>, target: &str, summary: &str, minutes_ago: i64) {
    let key = TargetKey::new(TargetId(target.into()), "web-vitals", "uptime");
    store
        .record_signal(
            &key.target,
            &key.plugin,
            &Signal {
                analyst_id: "baseline".into(),
                severity: Severity::Warning,
                summary: summary.into(),
                detail: None,
            },
            Utc::now() - chrono::Duration::minutes(minutes_ago),
        )
        .await
        .unwrap();
}

fn app(store: Arc<dyn Store>, token: Option<String>) -> axum::Router {
    test_router_with(
        store,
        vec![sample_target()],
        vec![Arc::new(TwoMetricPlugin)],
        token,
    )
}

#[tokio::test]
async fn signals_are_newest_first_and_respect_the_limit() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    signal(&store, "api", "first", 40).await;
    signal(&store, "api", "second", 20).await;
    signal(&store, "api", "third", 0).await;

    let res = test_get(&app(store, None), "/api/targets/api/signals?limit=2").await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json();
    let rows = body.as_array().unwrap();

    assert_eq!(rows.len(), 2, "{body}");
    assert_eq!(rows[0]["summary"], "third");
    assert_eq!(rows[1]["summary"], "second");
    assert_eq!(rows[0]["plugin"], "web-vitals");
    assert_eq!(rows[0]["analyst"], "baseline");
    assert_eq!(rows[0]["severity"], "warning");
    assert_eq!(rows[0]["detail"], Value::Null);
    assert!(
        rows[0]["first_at"]
            .as_str()
            .is_some_and(|s| s.contains('T')),
        "RFC 3339: {body}"
    );
}

#[tokio::test]
async fn another_targets_signals_are_excluded() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    signal(&store, "other", "not yours", 0).await;

    let body: Value = test_get(&app(store, None), "/api/targets/api/signals")
        .await
        .json();
    assert_eq!(body.as_array().unwrap().len(), 0, "{body}");
}

#[tokio::test]
async fn signals_require_the_token_when_one_is_configured() {
    let res = test_get(
        &app(Arc::new(FakeStore::new()), Some("s3cret".into())),
        "/api/targets/api/signals",
    )
    .await;
    assert_eq!(res.status(), 401);
}
