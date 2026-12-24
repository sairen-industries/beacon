//! A degraded or improved notice never delays the Down alarm that follows it.
//!
//! Rationale: the cooldown exists to damp a target flapping across Down, so
//! it counts from the last delivered Down alarm or recovery from Down. A
//! notice (Up to Degraded, Degraded to Up) is neither: it must not start the
//! cooldown, or a unit that degrades and then fails would have its alarm
//! held for a whole cooldown, and dropped outright if the outage ended
//! inside it. Flap damping itself stays exactly as it was, and notices are
//! no more throttled than before (they never were).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};

use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey, TargetState};
use beacon_core::notify::{AlertEvent, Notifier};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

const HOUR: Duration = Duration::from_secs(3600);
const MINUTE: Duration = Duration::from_secs(60);

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn slow() -> Outcome {
    Outcome::Degraded {
        status: 200,
        reason: None,
    }
}

/// `d` before now.
fn ago(d: Duration) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::from_std(d).unwrap()
}

/// One check of `sample_target` ("api", failure 3, recovery 2, degraded 2,
/// cooldown 15 minutes) probed through `probe_once` against a `FakeStore`,
/// delivering to a `RecordingNotifier`.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    fake: Arc<FakeStore>,
    store: Arc<dyn Store>,
    notifier: Arc<RecordingNotifier>,
}

impl Rig {
    fn new(script: Vec<Outcome>) -> Self {
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        let fake = Arc::new(FakeStore::new());
        Self {
            target,
            key,
            metric: Arc::new(ScriptedMetric::new(script)),
            store: fake.clone(),
            fake,
            notifier: Arc::new(RecordingNotifier::new()),
        }
    }

    /// Leave the store as earlier probes would have.
    async fn seed(&self, state: &TargetState) {
        self.fake.save_state(&self.key, state).await.unwrap();
    }

    async fn probe(&self, times: usize) {
        let notifiers: Vec<Arc<dyn Notifier>> = vec![self.notifier.clone()];
        for _ in 0..times {
            probe_once(
                &self.key,
                &self.target,
                &self.metric,
                &self.store,
                &notifiers,
                None,
                None,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn sent(&self) -> Vec<AlertEvent> {
        self.notifier.sent()
    }

    async fn state(&self) -> TargetState {
        self.fake.load_state(&self.key).await.unwrap()
    }
}

/// Every message's `(from, to)`, in order. Panics on a message that is not
/// a state change.
fn changes(sent: &[AlertEvent]) -> Vec<(HealthState, HealthState)> {
    sent.iter()
        .map(|e| {
            let c = e.state_change().expect("a state change");
            (c.from, c.to)
        })
        .collect()
}

#[tokio::test]
async fn a_down_right_after_a_degraded_notice_alarms_at_once() {
    let rig = Rig::new(vec![up(), slow(), slow(), down(), down(), down()]);

    rig.probe(6).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Up, HealthState::Degraded),
            (HealthState::Degraded, HealthState::Down),
        ],
        "the DEGRADED notice, then the Down alarm on its confirming probe: {sent:?}"
    );
}

#[tokio::test]
async fn a_down_right_after_an_improved_notice_alarms_at_once() {
    let rig = Rig::new(vec![up(), up(), down(), down(), down()]);
    rig.seed(&TargetState {
        state: HealthState::Degraded,
        ..TargetState::unknown(ago(HOUR))
    })
    .await;

    rig.probe(5).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Degraded, HealthState::Up),
            (HealthState::Up, HealthState::Down),
        ],
        "the IMPROVED notice, then the Down alarm on its confirming probe: {sent:?}"
    );
}

#[tokio::test]
async fn a_short_outage_after_a_notice_is_still_announced() {
    let rig = Rig::new(vec![
        up(),
        slow(),
        slow(),
        down(),
        down(),
        down(),
        up(),
        up(),
    ]);

    rig.probe(8).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Up, HealthState::Degraded),
            (HealthState::Degraded, HealthState::Down),
            (HealthState::Down, HealthState::Up),
        ],
        "an outage shorter than the cooldown is announced before its recovery: {sent:?}"
    );
}

#[tokio::test]
async fn a_delivered_notice_leaves_the_alert_times_alone() {
    let rig = Rig::new(vec![up(), slow(), slow()]);

    rig.probe(3).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![(HealthState::Up, HealthState::Degraded)],
        "{sent:?}"
    );
    let state = rig.state().await;
    assert_eq!(state.state, HealthState::Degraded);
    assert_eq!(
        state.last_alert_at, None,
        "a notice does not start the cooldown"
    );
    assert_eq!(state.last_alarm_attempt_at, None);
}

/// Regression guard (Review Focus 1). Red with the cooldown gate made
/// unreachable: three events.
#[tokio::test]
async fn a_down_right_after_a_recovery_still_waits_out_the_cooldown() {
    let rig = Rig::new(vec![
        down(),
        down(),
        down(),
        up(),
        up(),
        down(),
        down(),
        down(),
    ]);

    rig.probe(8).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Unknown, HealthState::Down),
            (HealthState::Down, HealthState::Up),
        ],
        "the second Down waits out the cooldown its recovery started: {sent:?}"
    );
    assert_eq!(rig.state().await.state, HealthState::Down);
}

/// Regression guard (Review Focus 1). Red with the cooldown gate made
/// unreachable: three events.
#[tokio::test]
async fn a_recovery_to_degraded_still_starts_the_cooldown() {
    let rig = Rig::new(vec![
        down(),
        down(),
        down(),
        slow(),
        slow(),
        down(),
        down(),
        down(),
    ]);

    rig.probe(8).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Unknown, HealthState::Down),
            (HealthState::Down, HealthState::Degraded),
        ],
        "a recovery to Degraded is a recovery from Down, and starts the cooldown: {sent:?}"
    );
    assert_eq!(rig.state().await.state, HealthState::Down);
}

/// Positive control: notices were never throttled by the cooldown, and
/// still are not.
#[tokio::test]
async fn notices_are_not_throttled_by_the_cooldown() {
    let rig = Rig::new(vec![slow(), slow(), up(), up(), slow(), slow()]);
    rig.seed(&TargetState {
        state: HealthState::Up,
        last_alert_at: Some(ago(MINUTE)),
        ..TargetState::unknown(ago(HOUR))
    })
    .await;

    rig.probe(6).await;

    let sent = rig.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Up, HealthState::Degraded),
            (HealthState::Degraded, HealthState::Up),
            (HealthState::Up, HealthState::Degraded),
        ],
        "every notice goes out: {sent:?}"
    );
}
