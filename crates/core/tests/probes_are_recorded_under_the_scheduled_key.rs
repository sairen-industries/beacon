//! A probe is recorded under the key the scheduler scheduled it under, never
//! under a key the metric makes up.
//!
//! Rationale: until this slice each metric's `probe()` hardcoded its own
//! result key. A metric whose `id()` changed without its `probe()` literal
//! changing recorded under a key nothing reads, and `/api/status` showed it
//! "unknown" forever. The scheduler owns identity; a metric only measures.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{HealthState, Outcome, Target, TargetKey};
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::scheduler::probe_once;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore};

/// Scheduled as `tls`. It returns only a measurement: there is no key it
/// could get wrong.
struct PlainMetric;

#[async_trait]
impl Metric for PlainMetric {
    fn id(&self) -> &str {
        "tls"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 0 },
            latency: None,
            samples: Vec::new(),
        }
    }
}

#[tokio::test]
async fn a_probe_is_recorded_and_evaluated_under_the_key_it_was_scheduled_under() {
    let target = sample_target();
    let scheduled = TargetKey::new(target.id.clone(), "web-vitals", "tls");
    let fake = Arc::new(FakeStore::new());
    let store: Arc<dyn Store> = fake.clone();
    let metric: Arc<dyn Metric> = Arc::new(PlainMetric);

    probe_once(&scheduled, &target, &metric, &store, &[], None, None).await;

    let recorded = fake.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].key, scheduled,
        "recorded under the scheduled key, not the metric's own"
    );
    let state = store.load_state(&scheduled).await.unwrap();
    assert_eq!(
        state.state,
        HealthState::Up,
        "evaluated under the scheduled key too"
    );
}
