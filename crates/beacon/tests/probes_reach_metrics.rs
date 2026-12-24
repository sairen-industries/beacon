//! A real plugin's probe reaches `/metrics` through the production wiring.
//!
//! Rationale: `/metrics` is tested as a pure `render` over rows, and the
//! scheduler is tested writing rows, each on its own. This drives the link
//! between them: a plugin's metric built by the binary's
//! `beacon_daemon::wiring::build_supervisor`, probed by the real scheduler
//! into a real `SqliteStore`, and rendered by the `/metrics` handler over
//! that same store and supervisor. Dropping any link fails here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::test_support::{test_get, test_router_with_supervisor};
use beacon_core::domain::{Outcome, Target};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::sample_target;
use beacon_daemon::wiring::build_supervisor;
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
        UiManifest {
            plugin_id: "trace".into(),
            nav_label: "Trace".into(),
            settings_schema: Vec::new(),
            target_kinds: Vec::new(),
        }
    }
}

const STATE_UP: &str =
    r#"beacon_target_state{target="api",plugin="trace",metric="tls",state="up"} 1"#;
const SAMPLE: &str =
    r#"beacon_probe_sample{target="api",plugin="trace",metric="tls",sample="days_remaining"} 11"#;

#[tokio::test]
async fn a_probe_reaches_metrics_through_the_real_wiring() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("trace.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin)];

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

    // Poll the scrape, not the store: the assertion is about what
    // Prometheus sees. `state="up"` needs `recovery_threshold` (2)
    // successes after `Unknown`, well inside 5 s at 20 ms per probe.
    let mut body = String::new();
    let mut reached = false;
    for _ in 0..250 {
        body = test_get(&app, "/metrics").await.text();
        let lines: Vec<&str> = body.lines().collect();
        if lines.contains(&STATE_UP) && lines.contains(&SAMPLE) {
            reached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        reached,
        "the probe's state and sample never reached /metrics within 5 s; last body:\n{body}"
    );

    let lines: Vec<&str> = body.lines().collect();
    assert!(
        lines.contains(&"beacon_ready 1"),
        "a running supervisor over a writable store is ready:\n{body}"
    );
    assert!(
        lines.contains(&"beacon_tasks_stopped 0"),
        "no probe task has stopped:\n{body}"
    );

    let _ = supervisor.apply(vec![]).await;
}
