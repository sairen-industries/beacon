//! A recovery from Down that no notifier accepted is owed, and retried
//! until it is delivered or the target goes down again.
//!
//! Rationale: a receiver that is restarting when a target comes back must
//! not leave it showing the target down until its next outage. The owed
//! recovery is kept on the check's state row, so a restart does not lose it,
//! and is retried with the back-off an undelivered Down alarm has. The late
//! message is the recovery it would have been: a `state_change` from `down`
//! whose `at` is when the target recovered. It is never sent beside a
//! failed probe, a new outage voids it, a check owed one gets no reminders,
//! and it never moves the times the alarm rules read, so no Down alarm is
//! later than it was before recoveries were owed.
//!
//! Each case seeds the store with what earlier probes left behind, with
//! margins of at least a minute.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use beacon_core::domain::{
    DownReason, HealthState, Outcome, OwedRecovery, Target, TargetKey, TargetState,
};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{NewSilence, Store};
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

fn unmeasured() -> Outcome {
    Outcome::Unmeasured {
        reason: "could not load the platform trust store".into(),
    }
}

/// `d` before now.
fn ago(d: Duration) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::from_std(d).unwrap()
}

/// Fails only its `n`th send (1-based) and records every attempt.
struct FailsNth {
    n: usize,
    attempts: Mutex<Vec<AlertEvent>>,
}

impl FailsNth {
    fn new(n: usize) -> Self {
        Self {
            n,
            attempts: Mutex::new(Vec::new()),
        }
    }
    fn attempts(&self) -> Vec<AlertEvent> {
        self.attempts.lock().unwrap().clone()
    }
}

#[async_trait]
impl Notifier for FailsNth {
    fn name(&self) -> &str {
        "fails-nth"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.push(event.clone());
        if attempts.len() == self.n {
            return Err(NotifyError::Transport("fails-nth".into(), "503".into()));
        }
        Ok(())
    }
}

/// Records every attempt and always fails.
#[derive(Default)]
struct Counting {
    attempts: Mutex<Vec<AlertEvent>>,
}

impl Counting {
    fn attempts(&self) -> Vec<AlertEvent> {
        self.attempts.lock().unwrap().clone()
    }
}

#[async_trait]
impl Notifier for Counting {
    fn name(&self) -> &str {
        "counting"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        self.attempts.lock().unwrap().push(event.clone());
        Err(NotifyError::Transport("counting".into(), "503".into()))
    }
}

/// An Up check owed the recovery of an announced outage: recovered
/// `recovered_ago` ago, 30 s after the first good probe, from an outage
/// that began 10 minutes before that and whose alarm was delivered a minute
/// in. The recovery was last attempted `attempted_ago` ago.
fn owing(recovered_ago: Duration, attempted_ago: Duration) -> TargetState {
    let recovered = ago(recovered_ago);
    let ended = recovered - chrono::Duration::seconds(30);
    let down_since = ended - chrono::Duration::minutes(10);
    TargetState {
        state: HealthState::Up,
        consecutive_successes: 2,
        streak_since: Some(ended),
        outage_since: Some(down_since),
        last_alert_at: Some(down_since + chrono::Duration::minutes(1)),
        last_alarm_attempt_at: Some(down_since + chrono::Duration::minutes(1)),
        owed_recovery: Some(OwedRecovery {
            at: recovered,
            down_since,
            ended_at: ended,
            last_attempt_at: ago(attempted_ago),
        }),
        ..TargetState::unknown(recovered)
    }
}

/// One check of `sample_target` ("api", failure 3, recovery 2, cooldown 15
/// minutes) probed through `probe_once`. Its script is all Up unless a test
/// says otherwise.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    store: Arc<dyn Store>,
}

impl Rig {
    fn new(script: Vec<Outcome>) -> Self {
        Self::with(ScriptedMetric::new(script), Arc::new(FakeStore::new()))
    }

    fn with(metric: ScriptedMetric, store: Arc<dyn Store>) -> Self {
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        Self {
            target,
            key,
            metric: Arc::new(metric),
            store,
        }
    }

    /// Leave the store as earlier probes would have.
    async fn seed(&self, state: &TargetState) {
        self.store.save_state(&self.key, state).await.unwrap();
    }

    async fn probe(&self, notifier: Arc<dyn Notifier>, times: usize) {
        self.probe_to(&[notifier], times).await;
    }

    async fn probe_to(&self, notifiers: &[Arc<dyn Notifier>], times: usize) {
        for _ in 0..times {
            probe_once(
                &self.key,
                &self.target,
                &self.metric,
                &self.store,
                notifiers,
                None,
                None,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn state(&self) -> TargetState {
        self.store.load_state(&self.key).await.unwrap()
    }

    /// A silence on this target from now for an hour.
    async fn silence_for_an_hour(&self) {
        let now = Utc::now();
        self.store
            .add_silence(&NewSilence {
                target: Some(self.target.id.clone()),
                starts_at: now,
                ends_at: now + chrono::Duration::hours(1),
                reason: Some("maintenance".into()),
                created_at: now,
            })
            .await
            .unwrap();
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

fn is_recovery(event: &AlertEvent) -> bool {
    event
        .state_change()
        .is_some_and(|c| c.from == HealthState::Down && c.to != HealthState::Down)
}

#[tokio::test]
async fn a_recovery_nobody_received_is_sent_on_the_next_probe() {
    let rig = Rig::with(
        ScriptedMetric::new(vec![down(), down(), down(), up(), up(), up()])
            .with_samples(vec![("latency_ms", 12.5)]),
        Arc::new(FakeStore::new()),
    );
    let notifier = Arc::new(FailsNth::new(2));

    rig.probe(notifier.clone(), 6).await;

    let attempts = notifier.attempts();
    assert_eq!(
        attempts.len(),
        3,
        "the alarm, the refused recovery, then the recovery again: {attempts:?}"
    );
    let (first, late) = (&attempts[1], &attempts[2]);
    let change = late.state_change().expect("a state change");
    assert_eq!(
        (change.from, change.to),
        (HealthState::Down, HealthState::Up)
    );
    assert_eq!(
        late.state_change(),
        first.state_change(),
        "the same change, with the time the target recovered"
    );
    assert_eq!(late.headline, first.headline);
    assert_eq!(late.outage, first.outage);
    assert!(late.outage.is_some());
    assert_eq!(late.samples, first.samples);
    assert!(late.incident.is_none() && first.incident.is_none());

    let state = rig.state().await;
    assert_eq!(state.owed_recovery, None, "delivered, so nothing is owed");
    let alarm_at = attempts[0].state_change().expect("the alarm").at;
    assert_eq!(
        state.last_alert_at,
        Some(alarm_at),
        "a late recovery moves no time the alarm rules read"
    );
}

#[tokio::test]
async fn a_failed_recovery_is_recorded_as_owed() {
    let rig = Rig::new(vec![down(), down(), down(), up(), up()]);
    let notifier = Arc::new(Counting::default());

    rig.probe(notifier.clone(), 5).await;

    let state = rig.state().await;
    assert_eq!(state.state, HealthState::Up);
    let owed = state.owed_recovery.expect("the recovery is owed");
    assert_eq!(owed.at, state.since);
    assert_eq!(owed.last_attempt_at, state.since);
    assert_eq!(Some(owed.down_since), state.outage_since);
}

#[tokio::test]
async fn an_owed_recovery_backs_off_as_an_alarm_does() {
    // Trying for 6 minutes at its last attempt, 4 minutes ago: not yet.
    let rig = Rig::new(vec![up()]);
    rig.seed(&owing(10 * MINUTE, 4 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 3).await;
    assert!(notifier.attempts().is_empty(), "{:?}", notifier.attempts());

    // Trying for 4 minutes at its last attempt, 6 minutes ago: due, once.
    let rig = Rig::new(vec![up()]);
    rig.seed(&owing(10 * MINUTE, 6 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 3).await;
    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(is_recovery(&attempts[0]), "{attempts:?}");

    // The gap is capped at the cooldown.
    let rig = Rig::new(vec![up()]);
    rig.seed(&owing(3 * HOUR, 16 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 1).await;
    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(is_recovery(&attempts[0]), "{attempts:?}");
}

/// Review Focus 4. Positive control; red with `deliver_owed_recovery`'s
/// outcome test removed.
#[tokio::test]
async fn an_owed_recovery_is_not_sent_beside_a_failed_probe_and_dies_with_the_next_outage() {
    let rig = Rig::new(vec![down(), down(), down(), up(), up(), up()]);
    let seeded = owing(2 * HOUR, 2 * HOUR);
    rig.seed(&seeded).await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 2).await;
    assert!(notifier.sent().is_empty(), "{:?}", notifier.sent());

    rig.probe(notifier.clone(), 1).await;
    assert_eq!(
        changes(&notifier.sent()),
        vec![(HealthState::Up, HealthState::Down)],
        "the Down alarm goes out alone and on time"
    );

    rig.probe(notifier.clone(), 3).await;
    let sent = notifier.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Up, HealthState::Down),
            (HealthState::Down, HealthState::Up),
        ],
        "{sent:?}"
    );
    let outage = sent[1].outage.expect("a recovery carries its outage");
    assert!(
        outage.started_at > seeded.owed_recovery.unwrap().down_since,
        "the recovery of the new outage, not the old one: {outage:?}"
    );
}

/// "Back up" must not follow failed probes: after two Down probes short of
/// the failure threshold, a probe that measured nothing new (unmeasured or
/// skipped) leaves the failures counting, so nothing is sent or written.
#[tokio::test]
async fn an_owed_recovery_is_not_sent_while_failures_are_counting() {
    let skipped = Outcome::Skipped {
        reason: "no response to measure".into(),
    };
    for last in [unmeasured(), skipped] {
        let rig = Rig::new(vec![down(), down(), last.clone()]);
        let seeded = owing(2 * HOUR, 2 * HOUR);
        rig.seed(&seeded).await;
        let notifier = Arc::new(RecordingNotifier::new());

        rig.probe(notifier.clone(), 3).await;

        let state = rig.state().await;
        assert_eq!(state.consecutive_failures, 2, "after {last}");
        assert!(
            notifier.sent().is_empty(),
            "a recovery was sent after two failed probes and then one {last}: {:?}",
            notifier.sent()
        );
        assert_eq!(state.owed_recovery, seeded.owed_recovery, "after {last}");
    }
}

/// Review Focus 3. Positive control; red with `deliver_owed_recovery`'s
/// `outage_since` test removed.
#[tokio::test]
async fn a_recovery_owed_for_an_earlier_outage_is_never_sent() {
    // A later outage came and went, and its recovery was dropped inside a
    // silence.
    let rig = Rig::new(vec![up()]);
    rig.seed(&TargetState {
        outage_since: Some(ago(HOUR)),
        ..owing(2 * HOUR, 2 * HOUR)
    })
    .await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 3).await;

    assert!(notifier.sent().is_empty(), "{:?}", notifier.sent());
}

/// Ruling 3. Red with `deliver_reminder` called for every state in the
/// `None` arm and its own Down guard removed.
#[tokio::test]
async fn a_check_owed_a_recovery_is_not_reminded_about() {
    let mut rig = Rig::new(vec![unmeasured()]);
    rig.target.remind_every = Some(Duration::from_millis(1));
    rig.seed(&TargetState {
        last_alert_at: Some(ago(HOUR)),
        ..owing(2 * HOUR, 2 * HOUR)
    })
    .await;
    let notifier = Arc::new(Counting::default());

    // A third unmeasured probe would open a BEACON fault.
    rig.probe(notifier.clone(), 2).await;

    let attempts = notifier.attempts();
    assert!(!attempts.is_empty(), "the owed recovery was attempted");
    assert!(
        attempts.iter().all(|e| e.reminder().is_none()),
        "no reminder for a check that is up: {attempts:?}"
    );
}

#[tokio::test]
async fn an_owed_recovery_goes_out_on_an_unmeasured_probe_without_samples() {
    let rig = Rig::with(
        ScriptedMetric::new(vec![unmeasured()]).with_samples(vec![("latency_ms", 12.5)]),
        Arc::new(FakeStore::new()),
    );
    rig.seed(&owing(2 * HOUR, 2 * HOUR)).await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 1).await;

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_recovery(&sent[0]), "{sent:?}");
    assert!(sent[0].samples.is_empty(), "{sent:?}");
}

/// Decision D3: `to` is the state the check is in now.
#[tokio::test]
async fn a_late_recovery_says_the_state_the_check_is_in_now() {
    let rig = Rig::new(vec![slow()]);
    rig.seed(&TargetState {
        state: HealthState::Degraded,
        ..owing(2 * HOUR, 2 * HOUR)
    })
    .await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 1).await;

    let sent = notifier.sent();
    assert_eq!(
        changes(&sent),
        vec![(HealthState::Down, HealthState::Degraded)]
    );
}

#[tokio::test]
async fn an_owed_recovery_of_an_announced_outage_is_sent_inside_a_silence() {
    let rig = Rig::new(vec![up()]);
    rig.seed(&owing(2 * HOUR, 2 * HOUR)).await;
    rig.silence_for_an_hour().await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 1).await;

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_recovery(&sent[0]), "{sent:?}");
}

/// Positive control; red with `deliver_owed_recovery`'s silence step
/// removed.
#[tokio::test]
async fn an_owed_recovery_of_an_unannounced_outage_is_held_inside_a_silence() {
    let rig = Rig::new(vec![up()]);
    let seeded = TargetState {
        last_alert_at: None,
        ..owing(2 * HOUR, 2 * HOUR)
    };
    rig.seed(&seeded).await;
    rig.silence_for_an_hour().await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 3).await;

    assert!(notifier.sent().is_empty(), "{:?}", notifier.sent());
    assert_eq!(rig.state().await.owed_recovery, seeded.owed_recovery);
}

/// Decision D6. Positive control.
#[tokio::test]
async fn no_recovery_is_owed_when_no_notifier_is_configured() {
    let rig = Rig::new(vec![down(), down(), down(), up(), up()]);

    rig.probe_to(&[], 5).await;

    let state = rig.state().await;
    assert_eq!(state.state, HealthState::Up);
    assert_eq!(state.owed_recovery, None);
}

/// Review Focus 5: the debt is read back in whole seconds and still matches
/// its outage.
#[tokio::test]
async fn an_owed_recovery_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    let open = || -> Arc<dyn Store> { Arc::new(SqliteStore::open(&path).unwrap()) };
    let notifier = Arc::new(FailsNth::new(2));

    let owed = {
        let rig = Rig::with(
            ScriptedMetric::new(vec![down(), down(), down(), up(), up()]),
            open(),
        );
        rig.probe(notifier.clone(), 5).await;
        rig.state().await.owed_recovery
    };
    let owed = owed.expect("the refused recovery is owed");

    let rig = Rig::with(ScriptedMetric::new(vec![up()]), open());
    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 3, "{attempts:?}");
    assert!(is_recovery(&attempts[2]), "{attempts:?}");
    assert_eq!(
        attempts[2].state_change().unwrap().at,
        owed.at,
        "the time the target recovered"
    );
    assert_eq!(rig.state().await.owed_recovery, None);
}

/// Lead's ruling D: a late recovery must not make the next outage's alarm
/// later than it is when the recovery is simply lost. The alarm was
/// delivered 15.5 minutes ago and the recovery 6 minutes ago was refused:
/// the next Down is outside the cooldown of the last delivered alert, so it
/// alarms on its confirming probe.
#[tokio::test]
async fn a_late_recovery_does_not_defer_the_next_alarm() {
    let rig = Rig::new(vec![up(), down(), down(), down()]);
    rig.seed(&owing(6 * MINUTE, 6 * MINUTE)).await;
    let notifier = Arc::new(RecordingNotifier::new());

    rig.probe(notifier.clone(), 4).await;

    let sent = notifier.sent();
    assert_eq!(
        changes(&sent),
        vec![
            (HealthState::Down, HealthState::Up),
            (HealthState::Up, HealthState::Down),
        ],
        "the late recovery, then the Down alarm on its confirming probe: {sent:?}"
    );
}
