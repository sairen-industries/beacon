//! A probe task that dies under the production wiring reaches `/api/ready`
//! and `/metrics`.
//!
//! Rationale: `Supervisor::task_counts` is tested over a hand-built
//! supervisor, and `/api/ready` over `api::test_support` rigs, each on its
//! own. This drives the link between them: a plugin's metric built by the
//! binary's `beacon_daemon::wiring::build_supervisor` panics on its first
//! probe, and the readiness handler and the `/metrics` handler over that same
//! supervisor both report the dead task. Dropping any link fails here. A
//! positive control runs the same rig with a healthy metric and must stay
//! ready, so the failure is the dead task and not the rig.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use beacon_core::api::test_support::{test_get, test_router_with_supervisor};
use beacon_core::domain::{Outcome, Target};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, PanickingMetric};
use beacon_daemon::wiring::build_supervisor;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "trace".into(),
        nav_label: "Trace".into(),
        settings_schema: Vec::new(),
        target_kinds: Vec::new(),
    }
}

/// Plugin `trace` whose one metric panics on every probe.
struct PanicPlugin;

impl Plugin for PanicPlugin {
    fn id(&self) -> &str {
        "trace"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(PanickingMetric)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        manifest()
    }
}

/// Copied from `probes_reach_metrics.rs`: a healthy metric, for the
/// positive control.
struct CertMetric;

#[async_trait]
impl Metric for CertMetric {
    fn id(&self) -> &str {
        "tls"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("days_remaining")] }
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(5)),
            samples: vec![("days_remaining".into(), 11.0)],
        }
    }
}

struct TracePlugin;

impl Plugin for TracePlugin {
    fn id(&self) -> &str {
        "trace"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(CertMetric)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        manifest()
    }
}

/// The binary's supervisor over a tempdir `SqliteStore`, one target applied,
/// and the router over that same store and supervisor.
async fn rig(
    plugin: Arc<dyn Plugin>,
) -> (
    tempfile::TempDir,
    Arc<beacon_core::supervisor::Supervisor>,
    axum::Router,
) {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("trace.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![plugin];

    let supervisor = Arc::new(build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    ));
    let report = supervisor.apply(vec![sample_target()]).await;
    assert!(
        report.failed.is_empty(),
        "the metric must build and start: {report:?}"
    );

    let app = test_router_with_supervisor(
        Arc::clone(&store),
        vec![sample_target()],
        plugins,
        Arc::clone(&supervisor),
    );
    (dir, supervisor, app)
}

#[tokio::test]
async fn a_dead_probe_task_reaches_readiness_and_metrics() {
    let (_dir, supervisor, app) = rig(Arc::new(PanicPlugin)).await;

    // Poll readiness: the task panics on its first probe, and the
    // supervisor only notices once its handle has finished.
    let mut last = test_get(&app, "/api/ready").await;
    for _ in 0..250 {
        if last.status() == StatusCode::SERVICE_UNAVAILABLE {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        last = test_get(&app, "/api/ready").await;
    }
    assert_eq!(
        last.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a dead probe task never made /api/ready 503 within 5 s; last body: {}",
        last.text()
    );
    let body: serde_json::Value = last.json();
    assert_eq!(
        body["tasks"],
        json!({"running": 0, "stopped": 1}),
        "the dead task must be counted as stopped: {body}"
    );
    assert_eq!(
        body["store"], "ok",
        "the store is healthy; only the task is dead: {body}"
    );

    let metrics = test_get(&app, "/metrics").await.text();
    let lines: Vec<&str> = metrics.lines().collect();
    assert!(
        lines.contains(&"beacon_ready 0"),
        "/metrics must report not ready:\n{metrics}"
    );
    assert!(
        lines.contains(&"beacon_tasks_stopped 1"),
        "/metrics must count the dead task:\n{metrics}"
    );

    let _ = supervisor.apply(vec![]).await;
}

#[tokio::test]
async fn a_healthy_probe_task_stays_ready() {
    let (_dir, supervisor, app) = rig(Arc::new(TracePlugin)).await;

    let res = test_get(&app, "/api/ready").await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "a running healthy task over a writable store is ready: {}",
        res.text()
    );
    // Zero tasks also reads as ready, so pin that the rig really runs one.
    let body: serde_json::Value = res.json();
    assert_eq!(
        body["tasks"],
        json!({"running": 1, "stopped": 0}),
        "the healthy rig must run exactly one task: {body}"
    );

    let _ = supervisor.apply(vec![]).await;
}
