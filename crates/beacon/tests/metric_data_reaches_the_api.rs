//! A sample a metric emits, and a signal an analyst raises from it, must be
//! readable through the API — through the real chain, not a store write
//! followed by a read.
//!
//! Rationale: the previous slice's final review found six Criticals of one
//! shape: a producer and a consumer each built correctly, with the call
//! connecting them nobody's job. This drives plugin -> factory -> Supervisor
//! -> scheduler -> SqliteStore -> router, and it builds the supervisor with
//! the production wiring itself (`beacon_daemon::wiring::build_supervisor`),
//! not a copy of it, so removing any link in `wiring` fails here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, Severity, Signal, Target, TargetId};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::sample_target;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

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

struct EchoAnalyst;

#[async_trait]
impl Analyst for EchoAnalyst {
    fn id(&self) -> &str {
        "echo"
    }
    fn inputs(&self) -> &[&str] {
        &["days_remaining"]
    }
    async fn observe(&mut self, _t: &TargetId, samples: &[f64], _dt: Duration) -> Vec<Signal> {
        vec![Signal {
            analyst_id: "echo".into(),
            severity: Severity::Info,
            summary: format!("saw {} days", samples[0]),
            detail: None,
        }]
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
        vec![Box::new(EchoAnalyst)]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "trace".into(),
            nav_label: "Trace".into(),
            settings_schema: Vec::new(),
            target_kinds: Vec::new(),
        }
    }
}

#[tokio::test]
async fn a_probed_sample_and_its_signal_are_readable_through_the_api() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("trace.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin)];
    let target = sample_target();

    let supervisor = beacon_daemon::wiring::build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    let report = supervisor.apply(vec![target.clone()]).await;
    assert!(
        report.failed.is_empty(),
        "the metric must build and start: {report:?}"
    );

    let app = test_router_with(Arc::clone(&store), vec![target], plugins, None);

    // Poll the API, not the store: the assertion is about what a client sees.
    let mut status = Value::Null;
    for _ in 0..100 {
        status = test_get(&app, "/api/status").await.json();
        if status[0]["metrics"][0]["samples"]["days_remaining"] == json!(11.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        status[0]["metrics"][0]["metric"], "tls",
        "the plugin's metric is listed: {status}"
    );
    assert_eq!(
        status[0]["metrics"][0]["samples"]["days_remaining"],
        json!(11.0),
        "the probed sample reaches /api/status: {status}"
    );

    let history: Value = test_get(&app, "/api/targets/api/history?plugin=trace&metric=tls")
        .await
        .json();
    assert_eq!(
        history[0]["samples"]["days_remaining"],
        json!(11.0),
        "and history: {history}"
    );

    // Analysts run in the target's host, fed after the probe is recorded,
    // so the signal can land after the sample is visible: poll for it too.
    let mut signals = Value::Null;
    for _ in 0..100 {
        signals = test_get(&app, "/api/targets/api/signals").await.json();
        if signals[0]["analyst"] == "echo" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        signals[0]["analyst"], "echo",
        "the analyst's signal reaches the API: {signals}"
    );
    assert_eq!(signals[0]["summary"], "saw 11 days");

    let _ = supervisor.apply(vec![]).await;
}
