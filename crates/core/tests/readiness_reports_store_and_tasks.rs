//! Proves `/api/ready` reports whether BEACON can still do its job.
//!
//! Rationale (row 7.5): `/api/health` answers "the process is up", which
//! stays true while the store cannot write or a probe task has died and its
//! target is silently unmonitored. Readiness must turn 503 in both cases, a
//! stuck writer must report "timed out" instead of hanging the container
//! health check, and the endpoint must answer without a token, as
//! `/api/health` does, since the health check carries none.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use beacon_core::api::test_support::{test_get, test_router_with, test_router_with_supervisor};
use beacon_core::domain::{Target, TargetKey};
use beacon_core::plugin::Metric;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore, PanickingMetric, PingSide, ScriptedMetric};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_healthy_store_and_no_dead_tasks_is_ready() {
    let app = test_router_with(Arc::new(FakeStore::new()), vec![], vec![], None);

    let res = test_get(&app, "/api/ready").await;

    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.json::<Value>(),
        json!({
            "status": "ready",
            "store": "ok",
            "tasks": {"running": 0, "stopped": 0},
            "targets_not_running": 0
        })
    );
}

#[tokio::test]
async fn every_readiness_request_pings_the_store_once() {
    let store = Arc::new(FakeStore::new());
    let app = test_router_with(Arc::clone(&store) as Arc<dyn Store>, vec![], vec![], None);

    // Each answer is a fresh write, never a cached one: a store that broke
    // after the last check must turn the next check 503.
    for expected in 1..=2 {
        let res = test_get(&app, "/api/ready").await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(store.ping_count(), expected, "after {expected} request(s)");
    }
}

#[tokio::test]
async fn a_store_that_cannot_write_is_not_ready() {
    let store = Arc::new(FakeStore::new());
    store.fail_ping(PingSide::Write);
    let app = test_router_with(store, vec![], vec![], None);

    let res = test_get(&app, "/api/ready").await;

    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = res.json::<Value>();
    assert_eq!(body["store"], "write failed");
    assert_eq!(body["status"], "not_ready");
}

#[tokio::test]
async fn a_store_that_cannot_read_is_not_ready() {
    let store = Arc::new(FakeStore::new());
    store.fail_ping(PingSide::Read);
    let app = test_router_with(store, vec![], vec![], None);

    let res = test_get(&app, "/api/ready").await;

    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = res.json::<Value>();
    assert_eq!(body["store"], "read failed");
    assert_eq!(body["status"], "not_ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_writer_times_out_instead_of_hanging() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(&dir.path().join("beacon.db")).unwrap());
    let app = test_router_with(Arc::clone(&store) as Arc<dyn Store>, vec![], vec![], None);
    let hold = store.hold_writer_for_test();

    let res = tokio::time::timeout(Duration::from_secs(3), test_get(&app, "/api/ready"))
        .await
        .expect("readiness answers within the health check's 3 s timeout");

    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.json::<Value>()["store"], "timed out");
    drop(hold);
}

/// Every target gets one metric that panics on its first probe.
fn panicking_factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let metric: Arc<dyn Metric> = Arc::new(PanickingMetric);
        let key = TargetKey::new(t.id.clone(), "p", metric.id());
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    })
}

#[tokio::test]
async fn a_dead_task_makes_it_not_ready() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        panicking_factory(),
        CancellationToken::new(),
    ));
    let target = sample_target();
    supervisor.apply(vec![target.clone()]).await;
    let app = test_router_with_supervisor(store, vec![target], vec![], Arc::clone(&supervisor));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut res = test_get(&app, "/api/ready").await;
    while res.status() != StatusCode::SERVICE_UNAVAILABLE {
        assert!(
            Instant::now() < deadline,
            "readiness never turned 503; last status {}, body {}",
            res.status(),
            res.text()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        res = test_get(&app, "/api/ready").await;
    }

    let body = res.json::<Value>();
    assert_eq!(body["tasks"], json!({"running": 0, "stopped": 1}));
    assert_eq!(body["store"], "ok");
    assert_eq!(body["status"], "not_ready");

    supervisor.shutdown().await;
}

#[tokio::test]
async fn readiness_needs_no_token() {
    let app = test_router_with(Arc::new(FakeStore::new()), vec![], vec![], Some("t".into()));

    let res = test_get(&app, "/api/ready").await;

    assert_eq!(res.status(), StatusCode::OK);
}

/// Every target gets one scripted metric that probes once an hour; the
/// one named in `failing` fails to build, as a plugin's `prepare` would.
fn failing_factory(failing: Arc<std::sync::Mutex<Option<String>>>) -> MetricFactory {
    Arc::new(move |t: &Target| {
        if failing.lock().unwrap().as_deref() == Some(t.name.as_str()) {
            return Err(format!(
                "could not prepare p/m for target {}: bad setting",
                t.name
            ));
        }
        let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![
            beacon_core::domain::Outcome::Up { status: 200 },
        ]));
        let key = TargetKey::new(t.id.clone(), "p", "m");
        Ok(vec![(key, metric, Duration::from_secs(3600))])
    })
}

fn named(name: &str) -> Target {
    let mut t = sample_target();
    t.id = beacon_core::domain::TargetId(name.into());
    t.name = name.into();
    t
}

#[tokio::test]
async fn a_configured_target_that_is_not_running_makes_it_not_ready() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let failing = Arc::new(std::sync::Mutex::new(Some("bad".to_string())));
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        failing_factory(failing),
        CancellationToken::new(),
    ));
    let targets = vec![named("api"), named("bad")];
    supervisor.apply(targets.clone()).await;
    let app = test_router_with_supervisor(store, targets, vec![], Arc::clone(&supervisor));

    let res = test_get(&app, "/api/ready").await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        res.json::<Value>(),
        json!({
            "status": "not_ready",
            "store": "ok",
            "tasks": {"running": 1, "stopped": 0},
            "targets_not_running": 1
        })
    );
    let metrics = test_get(&app, "/metrics").await.text();
    assert!(
        metrics.lines().any(|l| l == "beacon_ready 0"),
        "beacon_ready must follow readiness:\n{metrics}"
    );
    supervisor.shutdown().await;
}

// Positive control (Review Focus 3): passes before the fix too.
#[tokio::test]
async fn a_running_target_whose_rebuild_failed_stays_ready() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let failing = Arc::new(std::sync::Mutex::new(None));
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        failing_factory(Arc::clone(&failing)),
        CancellationToken::new(),
    ));
    let targets = vec![named("api")];
    supervisor.apply(targets.clone()).await;
    *failing.lock().unwrap() = Some("api".into());
    assert_eq!(supervisor.apply(targets.clone()).await.failed.len(), 1);
    let app = test_router_with_supervisor(store, targets, vec![], Arc::clone(&supervisor));

    let res = test_get(&app, "/api/ready").await;
    assert_eq!(res.status(), StatusCode::OK, "{}", res.text());
    assert_eq!(res.json::<Value>()["targets_not_running"], 0);
    supervisor.shutdown().await;
}
