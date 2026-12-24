//! Shutdown must not wait out an in-flight probe.
//!
//! Rationale: cancellation was originally only observed between ticks, so a
//! probe already in flight when SIGTERM arrives ran to its full timeout
//! first. With a generous per-target timeout that exceeds Docker's SIGKILL
//! grace period, turning every `docker stop` into a kill — undercutting this
//! product's whole reason for handling SIGTERM at all.

#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, Target, TargetKey};
use beacon_core::notify::NotifierSet;
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::scheduler::run_target;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore};
use tokio_util::sync::CancellationToken;

/// A metric that hangs far longer than any shutdown should wait.
struct SlowMetric;

#[async_trait::async_trait]
impl Metric for SlowMetric {
    fn id(&self) -> &str {
        "slow"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_secs(30)),
            samples: Vec::new(),
        }
    }
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_in_flight_probe() {
    let mut target = sample_target();
    target.interval = Duration::from_millis(10);

    let cancel = CancellationToken::new();
    let child = cancel.child_token();

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    let interval = target.interval;
    let handle = tokio::spawn(run_target(
        key,
        target,
        Arc::new(SlowMetric) as Arc<dyn Metric>,
        interval,
        Arc::new(FakeStore::new()) as Arc<dyn Store>,
        NotifierSet::default(),
        None,
        None,
        child,
    ));

    // Let a probe get in flight, then cancel.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = std::time::Instant::now();
    cancel.cancel();

    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("run_target must stop promptly, not wait out the 30s probe")
        .expect("task should not panic");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown took {:?}; an in-flight probe must not hold the daemon open",
        started.elapsed()
    );
}
