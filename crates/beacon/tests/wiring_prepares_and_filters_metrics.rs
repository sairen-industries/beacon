//! The production metric factory prepares every applicable metric before a
//! target runs, and schedules nothing that does not apply.
//!
//! Rationale (row 1.1): fallible setup used to be one hardcoded uptime case
//! in main.rs, so any other metric's setup failure could only surface inside
//! `probe`, where every available outcome was wrong.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Outcome, Target};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, PrepareError, Sample, UiManifest};
use beacon_core::supervisor::ApplyFailure;
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric, StubPlugin};
use beacon_daemon::wiring::{build_supervisor, metric_factory_for};
use tokio_util::sync::CancellationToken;

/// Counts `prepare` calls, so the test can prove the factory makes them.
struct CountingMetric(Arc<AtomicUsize>);

#[async_trait]
impl Metric for CountingMetric {
    fn id(&self) -> &str {
        "counting"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(3600)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    fn prepare(&self, _target: &Target) -> Result<(), PrepareError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 0 },
            latency: None,
            samples: Vec::new(),
        }
    }
}

struct TestPlugin(Vec<Arc<dyn Metric>>);

impl Plugin for TestPlugin {
    fn id(&self) -> &str {
        "test"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        self.0.clone()
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

#[test]
fn the_factory_calls_prepare_for_every_applicable_metric() {
    let calls = Arc::new(AtomicUsize::new(0));
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TestPlugin(vec![Arc::new(CountingMetric(
        calls.clone(),
    ))]))];
    let pairs = metric_factory_for(plugins)(&sample_target()).unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "prepare runs before the target is scheduled"
    );
}

#[test]
fn an_inapplicable_metric_is_not_scheduled() {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TestPlugin(vec![
        Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }])),
        Arc::new(
            ScriptedMetric::new(vec![Outcome::Up { status: 0 }])
                .with_id("tls")
                .https_only(),
        ),
    ]))];
    let mut target = sample_target();
    target.address = beacon_core::domain::Address::Url("http://example.com/".parse().unwrap());
    let pairs = metric_factory_for(plugins)(&target).unwrap();
    let metrics: Vec<&str> = pairs.iter().map(|(k, _, _)| k.metric.as_str()).collect();
    assert_eq!(metrics, vec!["uptime"]);
}

#[tokio::test]
async fn a_failing_prepare_fails_the_whole_target_loudly() {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TestPlugin(vec![
        Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }])),
        Arc::new(
            ScriptedMetric::new(vec![Outcome::Up { status: 0 }])
                .with_id("tls")
                .failing_prepare("no trust store"),
        ),
    ]))];
    let supervisor = build_supervisor(
        Arc::new(FakeStore::new()),
        vec![],
        plugins,
        CancellationToken::new(),
    );
    let report = supervisor.apply(vec![sample_target()]).await;
    assert!(report.added.is_empty(), "no partial fan-out: {report:?}");
    let (name, failure) = &report.failed[0];
    assert_eq!(name, "api");
    let ApplyFailure::MetricBuild(message) = failure else {
        panic!("expected MetricBuild, got {failure:?}")
    };
    assert!(
        message.contains("test/tls") && message.contains("no trust store"),
        "{message}"
    );
}
