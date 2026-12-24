//! Every alert carries a headline, the probe's samples and, on recovery, the
//! downtime.
//!
//! Rationale (rows 5.1, 5.2): a bare "down" sends the on-call person to the
//! dashboard, and incident reports quote the downtime.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use beacon_core::domain::{DownReason, HealthState, Outcome, TargetKey};
use beacon_core::notify::{AlertEvent, AlertKind, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

async fn drive(
    metric: ScriptedMetric,
    probes: usize,
) -> (Vec<beacon_core::notify::AlertEvent>, Arc<FakeStore>) {
    let target = sample_target(); // name "api", failure 3, recovery 2
    let metric: Arc<dyn Metric> = Arc::new(metric);
    let fake = Arc::new(FakeStore::new());
    let store: Arc<dyn Store> = fake.clone();
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..probes {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (notifier.sent(), fake)
}

#[tokio::test]
async fn a_down_alert_without_a_describe_gets_core_s_line() {
    let (sent, _) = drive(ScriptedMetric::new(vec![down()]), 3).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].headline, "api: uptime is down: connection refused");
}

#[tokio::test]
async fn a_metric_s_describe_writes_the_headline() {
    let (sent, _) = drive(
        ScriptedMetric::new(vec![down()]).with_headline("example.com is not responding"),
        3,
    )
    .await;
    assert_eq!(sent[0].headline, "example.com is not responding");
}

#[tokio::test]
async fn an_alert_carries_the_triggering_probe_s_samples() {
    let metric = ScriptedMetric::new(vec![down()]).with_samples(vec![("latency_ms", 1234.0)]);
    let (sent, _) = drive(metric, 3).await;
    assert_eq!(sent[0].samples, vec![("latency_ms".to_string(), 1234.0)]);
}

#[tokio::test]
async fn a_recovery_carries_the_outage_from_first_failure_to_first_success() {
    let up = Outcome::Up { status: 200 };
    let metric = ScriptedMetric::new(vec![
        up.clone(),
        up.clone(),
        down(),
        down(),
        down(),
        up.clone(),
        up,
    ]);
    let (sent, fake) = drive(metric, 7).await;
    let recovery = sent
        .iter()
        .find(|e| e.outage.is_some())
        .expect("a recovery with an outage");
    let probes = fake.recorded();
    let outage = recovery.outage.unwrap();
    assert_eq!(outage.started_at, probes[2].at, "first failed probe");
    assert_eq!(outage.ended_at, probes[5].at, "first good probe");
    assert_eq!(
        outage.duration,
        (probes[5].at - probes[2].at).to_std().unwrap()
    );
    assert!(
        recovery
            .headline
            .starts_with("api: uptime is back up after "),
        "{}",
        recovery.headline
    );
}

#[tokio::test]
async fn a_fault_opening_has_a_beacon_headline() {
    let unmeasured = Outcome::Unmeasured {
        reason: "trust store".into(),
    };
    let (sent, _) = drive(ScriptedMetric::new(vec![unmeasured]), 3).await;
    let opening = sent
        .iter()
        .find(|e| matches!(e.kind, AlertKind::BeaconFault(_)))
        .unwrap();
    assert_eq!(
        opening.headline,
        "BEACON cannot measure uptime for api (a BEACON problem, not the site)"
    );
}

/// Fails the first attempt, then accepts; records every attempt.
struct FailsOnce {
    attempts: Mutex<Vec<AlertEvent>>,
}

#[async_trait::async_trait]
impl Notifier for FailsOnce {
    fn name(&self) -> &str {
        "fails-once"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.push(event.clone());
        if attempts.len() == 1 {
            Err(NotifyError::Transport("fails-once".into(), "503".into()))
        } else {
            Ok(())
        }
    }
}

/// Probe once per scripted outcome with a zero cooldown, so an alarm whose
/// first delivery failed is retried on the very next probe. Returns every
/// delivery attempt.
async fn retry_after(last: Outcome) -> Vec<AlertEvent> {
    let mut target = sample_target(); // failure 3, recovery 2
    target.alert_cooldown = Duration::ZERO;
    let script = vec![down(), down(), down(), last];
    let steps = script.len();
    let metric: Arc<dyn Metric> =
        Arc::new(ScriptedMetric::new(script).with_samples(vec![("latency_ms", 1234.0)]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(FailsOnce {
        attempts: Mutex::new(Vec::new()),
    });
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..steps {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }
    let attempts = notifier.attempts.lock().unwrap().clone();
    assert_eq!(
        attempts.len(),
        2,
        "the failed alarm, then its retry: {attempts:?}"
    );
    assert_eq!(
        attempts[1].state_change().expect("a state change").to,
        HealthState::Down
    );
    attempts
}

/// A Down alarm retried on a success short of `recovery_threshold` must not
/// carry that success's samples: they describe a healthy probe, and would
/// sit beside a headline and reason that say the site is down.
#[tokio::test]
async fn a_down_retry_from_a_success_carries_no_samples() {
    let attempts = retry_after(Outcome::Up { status: 200 }).await;
    assert!(
        attempts[1].samples.is_empty(),
        "a Down alarm must not carry an Up probe's samples: {:?}",
        attempts[1].samples
    );
}

/// Positive control: a retry fired by a probe that is itself Down carries
/// that probe's samples, which do explain the alarm.
#[tokio::test]
async fn a_down_retry_from_a_down_probe_carries_its_samples() {
    let attempts = retry_after(down()).await;
    assert_eq!(
        attempts[1].samples,
        vec![("latency_ms".to_string(), 1234.0)]
    );
}
