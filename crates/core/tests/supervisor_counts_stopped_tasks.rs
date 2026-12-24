//! Proves the supervisor tells a running probe task from one that has died.
//!
//! Readiness (row 7.5) must notice a probe task that panicked: until the
//! next `apply` respawns it, its target is silently unmonitored. A
//! `PanickingMetric` for one target and a healthy `ScriptedMetric` for
//! another must count as one running and one stopped, not two running.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::plugin::Metric;
use beacon_core::supervisor::{MetricFactory, Supervisor, TaskCounts};
use beacon_core::testing::{sample_target, FakeStore, PanickingMetric, ScriptedMetric};
use tokio_util::sync::CancellationToken;

fn named(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t
}

/// `bad` gets a metric that panics on its first probe; every other target
/// gets one that is always up.
fn factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let metric: Arc<dyn Metric> = if t.name == "bad" {
            Arc::new(PanickingMetric)
        } else {
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]))
        };
        let key = TargetKey::new(t.id.clone(), "p", metric.id());
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    })
}

fn supervisor() -> Supervisor {
    Supervisor::new(
        Arc::new(FakeStore::new()),
        vec![],
        factory(),
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn a_panicked_task_counts_as_stopped() {
    let sup = supervisor();
    sup.apply(vec![named("bad"), named("good")]).await;

    let want = TaskCounts {
        running: 1,
        stopped: 1,
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last = sup.task_counts().await;
    while last != want {
        assert!(
            Instant::now() < deadline,
            "task counts never reached {want:?}; last seen {last:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        last = sup.task_counts().await;
    }

    sup.shutdown().await;
}

#[tokio::test]
async fn a_fresh_supervisor_holds_no_tasks() {
    let sup = supervisor();
    assert_eq!(
        sup.task_counts().await,
        TaskCounts {
            running: 0,
            stopped: 0,
        }
    );
}
