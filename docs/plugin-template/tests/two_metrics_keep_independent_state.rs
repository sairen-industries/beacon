//! Mandatory test 1: two metrics on one target keep independent state and
//! neither flaps the other.
//!
//! Rationale: this is the composite-key regression `crates/core`'s own
//! `store_keys_state_per_metric.rs` guards, and the design spec's
//! self-review notes flag it as "where a subtle bug would hide" for any new
//! plugin: a wrong `TargetKey` corrupts state silently, and the symptom (two
//! metrics flapping each other) shows up far from the cause. A copied
//! plugin with two metrics must prove this itself, not merely inherit
//! `plugin-web-vitals`'s coverage.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore};
use tokio_util::sync::CancellationToken;

/// Reports a fixed `Outcome`, and the scheduler stamps the key the factory
/// scheduled it under -- standing in for `ExampleMetric` and a second,
/// hypothetical metric a real plugin would add.
struct FixedMetric {
    metric_id: &'static str,
    outcome: Outcome,
}

#[async_trait::async_trait]
impl Metric for FixedMetric {
    fn id(&self) -> &str {
        self.metric_id
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: self.outcome.clone(),
            latency: Some(Duration::from_millis(5)),
            samples: Vec::new(),
        }
    }
}

/// Mirrors `TemplatePlugin::metrics()` producing two metrics per target: one
/// healthy, one failing, each independently scheduled.
fn two_metric_factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let up_key = TargetKey::new(t.id.clone(), "template", "example");
        let up: Arc<dyn Metric> = Arc::new(FixedMetric {
            metric_id: "example",
            outcome: Outcome::Up { status: 0 },
        });

        let down_key = TargetKey::new(t.id.clone(), "template", "second");
        let down: Arc<dyn Metric> = Arc::new(FixedMetric {
            metric_id: "second",
            outcome: Outcome::Down {
                reason: DownReason::ConnectRefused,
            },
        });

        let up_interval = up.interval();
        let down_interval = down.interval();
        Ok(vec![
            (up_key, up, up_interval),
            (down_key, down, down_interval),
        ])
    })
}

#[tokio::test]
async fn two_metrics_on_one_target_keep_independent_state() {
    let mut target = sample_target();
    target.interval = Duration::from_millis(20);
    target.failure_threshold = 1; // confirm Down on the first probe

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let cancel = CancellationToken::new();
    let supervisor = Supervisor::new(
        Arc::clone(&store),
        Vec::<Arc<dyn Notifier>>::new(),
        two_metric_factory(),
        cancel.clone(),
    );

    let report = supervisor.apply(vec![target.clone()]).await;
    assert!(
        report.failed.is_empty(),
        "both metrics must start: {:?}",
        report.failed
    );

    tokio::time::sleep(Duration::from_millis(150)).await;
    supervisor.shutdown().await;

    let up_state = store
        .load_state(&TargetKey::new(target.id.clone(), "template", "example"))
        .await
        .unwrap();
    let down_state = store
        .load_state(&TargetKey::new(target.id.clone(), "template", "second"))
        .await
        .unwrap();

    assert_eq!(
        up_state.state,
        beacon_core::domain::HealthState::Up,
        "the healthy metric must not be dragged Down by its sibling"
    );
    assert_eq!(
        down_state.state,
        beacon_core::domain::HealthState::Down,
        "the failing metric must report Down independent of its healthy sibling"
    );
}
