//! A Down alarm that no notifier accepted is tried again on the next probe,
//! then at a gap that about doubles, capped at the cooldown.
//!
//! Rationale: a receiver that is away for 40 seconds when a target goes
//! down must not cost the operator a whole `alert_cooldown`. The wait before
//! a retry is as long as the alarm had already been trying at its last
//! attempt, never more than the cooldown, so no retry is later than it was
//! when every retry waited the full cooldown, and a webhook that accepts
//! nothing is still not attempted on every probe.
//!
//! Each case seeds the store with what earlier probes left behind, with
//! margins of at least a minute, so the back-off is never driven by probes
//! microseconds apart. The first retry is the exception: its wait is zero.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey, TargetState};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric};

const HOUR: Duration = Duration::from_secs(3600);
const MINUTE: Duration = Duration::from_secs(60);
const SECOND: Duration = Duration::from_secs(1);

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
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

/// Fails its first `n` sends and records every attempt.
struct FailsFirst {
    n: usize,
    attempts: Mutex<Vec<AlertEvent>>,
}

impl FailsFirst {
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
impl Notifier for FailsFirst {
    fn name(&self) -> &str {
        "fails-first"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.push(event.clone());
        if attempts.len() <= self.n {
            return Err(NotifyError::Transport("fails-first".into(), "503".into()));
        }
        Ok(())
    }
}

/// A Down outage whose alarm was never delivered: confirmed `down_for` ago,
/// a minute after its first failed probe, and last attempted `attempted_ago`
/// ago.
///
/// Both times are counted back from one reading of the clock. Two readings
/// would put the attempt a few microseconds further from `since` than the
/// probe that follows is from the attempt, and a wait that is exactly due
/// would then depend on how long the machine paused between them.
fn unannounced(down_for: Duration, attempted_ago: Duration) -> TargetState {
    let now = Utc::now();
    let before = |d: Duration| now - chrono::Duration::from_std(d).unwrap();
    let since = before(down_for);
    let first_failure = since - chrono::Duration::minutes(1);
    TargetState {
        state: HealthState::Down,
        consecutive_failures: 3,
        streak_since: Some(first_failure),
        outage_since: Some(first_failure),
        last_alert_at: None,
        last_alarm_attempt_at: Some(before(attempted_ago)),
        ..TargetState::unknown(since)
    }
}

/// One check of `sample_target` ("api", failure 3, recovery 2, cooldown 15
/// minutes) probed through `probe_once`. Its script is all Down unless a
/// test says otherwise.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    store: Arc<dyn Store>,
}

impl Rig {
    fn new(script: Vec<Outcome>) -> Self {
        Self::on(script, Arc::new(FakeStore::new()))
    }

    fn on(script: Vec<Outcome>, store: Arc<dyn Store>) -> Self {
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        Self {
            target,
            key,
            metric: Arc::new(ScriptedMetric::new(script)),
            store,
        }
    }

    /// Leave the store as earlier probes would have.
    async fn seed(&self, state: &TargetState) {
        self.store.save_state(&self.key, state).await.unwrap();
    }

    async fn probe(&self, notifier: Arc<dyn Notifier>, times: usize) {
        let notifiers = vec![notifier];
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

    async fn state(&self) -> TargetState {
        self.store.load_state(&self.key).await.unwrap()
    }
}

/// Whether `event` is a Down alarm, fresh or retried.
fn is_down_alarm(event: &AlertEvent) -> bool {
    event
        .state_change()
        .is_some_and(|c| c.to == HealthState::Down)
}

#[tokio::test]
async fn a_failed_alarm_is_retried_on_the_next_probe() {
    let rig = Rig::new(vec![down()]);
    let notifier = Arc::new(FailsFirst::new(1));

    rig.probe(notifier.clone(), 4).await;

    let attempts = notifier.attempts();
    assert_eq!(
        attempts.len(),
        2,
        "the failed alarm, then its retry on the very next probe: {attempts:?}"
    );
    let retry = attempts[1].state_change().expect("a state change");
    assert_eq!(
        (retry.from, retry.to),
        (HealthState::Down, HealthState::Down)
    );
    assert!(
        rig.state().await.last_alert_at.is_some(),
        "the retry was delivered"
    );
}

#[tokio::test]
async fn the_second_retry_waits_as_long_as_the_first_took() {
    // It had been trying for 30 s at its last attempt, and 90 s have passed.
    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(2 * MINUTE, 90 * SECOND)).await;
    let notifier = Arc::new(Counting::default());

    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(is_down_alarm(&attempts[0]), "{attempts:?}");
}

#[tokio::test]
async fn a_retry_is_not_due_until_the_gap_has_doubled() {
    // Trying for 6 minutes at its last attempt, 4 minutes ago: not yet.
    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(10 * MINUTE, 4 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 3).await;
    let attempts = notifier.attempts();
    assert!(attempts.is_empty(), "not due yet: {attempts:?}");

    // Trying for 4 minutes at its last attempt, 6 minutes ago: due, once.
    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(10 * MINUTE, 6 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 3).await;
    let attempts = notifier.attempts();
    assert_eq!(
        attempts.len(),
        1,
        "due on the first probe, then not again: {attempts:?}"
    );
    assert!(is_down_alarm(&attempts[0]), "{attempts:?}");
}

/// Positive control: the cap is the cooldown, as the whole wait was.
#[tokio::test]
async fn the_gap_is_capped_at_the_cooldown() {
    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(3 * HOUR, 16 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 1).await;
    assert_eq!(notifier.attempts().len(), 1, "{:?}", notifier.attempts());

    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(3 * HOUR, 14 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());
    rig.probe(notifier.clone(), 3).await;
    assert!(notifier.attempts().is_empty(), "{:?}", notifier.attempts());
}

/// Review Focus 3: a failed attempt from before this outage was confirmed
/// belongs to an earlier one.
#[tokio::test]
async fn an_earlier_outages_attempt_does_not_pace_this_ones_alarm() {
    let rig = Rig::new(vec![down()]);
    rig.seed(&unannounced(MINUTE, 5 * MINUTE)).await;
    let notifier = Arc::new(Counting::default());

    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(is_down_alarm(&attempts[0]), "{attempts:?}");
}

#[tokio::test]
async fn an_alarm_the_cooldown_deferred_backs_off_from_when_it_could_first_go() {
    // The cooldown deferred this outage's alarm until 30 s ago, when it was
    // first attempted; that failed, and was tried again 20 s ago. It had
    // been trying for 10 s then, so it is due again now.
    let rig = Rig::new(vec![down()]);
    rig.seed(&TargetState {
        last_alert_at: Some(ago(15 * MINUTE + 30 * SECOND)),
        ..unannounced(14 * MINUTE, 20 * SECOND)
    })
    .await;
    let notifier = Arc::new(Counting::default());

    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(is_down_alarm(&attempts[0]), "{attempts:?}");
}

#[tokio::test]
async fn an_unmeasured_probe_retries_on_the_same_back_off() {
    let rig = Rig::new(vec![unmeasured()]);
    rig.seed(&unannounced(2 * MINUTE, 90 * SECOND)).await;
    let notifier = Arc::new(Counting::default());

    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let retry = attempts[0].state_change().expect("a state change");
    assert_eq!(
        (retry.from, retry.to),
        (HealthState::Down, HealthState::Down)
    );
}

/// The seconds, after the first attempt on the confirming probe, at which a
/// check probed every `interval` seconds attempts its undelivered alarm
/// again, up to `until` seconds. Each probe is played by seeding a fresh
/// store with what the probes before it left behind, shifted to now.
async fn attempts_every(interval: u64, until: u64) -> Vec<u64> {
    let mut last = 0;
    let mut attempted = Vec::new();
    for at in (interval..=until).step_by(interval as usize) {
        let rig = Rig::new(vec![down()]);
        rig.seed(&unannounced(
            Duration::from_secs(at),
            Duration::from_secs(at - last),
        ))
        .await;
        let notifier = Arc::new(Counting::default());
        rig.probe(notifier.clone(), 1).await;
        if !notifier.attempts().is_empty() {
            last = at;
            attempted.push(at);
        }
    }
    attempted
}

/// The lead's ruling: no attempt is later than at `cf38a44`, where every
/// retry waited one `alert_cooldown`, so attempts fell at 15:00 and 30:00.
/// The back-off adds the early ones and still makes those two.
#[tokio::test]
async fn a_dead_webhook_is_still_tried_at_every_cooldown_from_the_first_attempt() {
    assert_eq!(
        attempts_every(30, 30 * 60).await,
        vec![30, 60, 120, 240, 480, 15 * 60, 30 * 60],
        "a 30-second check"
    );
    assert_eq!(
        attempts_every(45, 30 * 60).await,
        vec![45, 90, 180, 360, 720, 15 * 60, 30 * 60],
        "a 45-second check"
    );
}

/// Review Focus 5: the store keeps whole seconds, so the first attempt,
/// made on the confirming probe, reads back in the same second as `since`
/// and still counts as this outage's.
#[tokio::test]
async fn the_first_retry_is_due_after_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    let open = || -> Arc<dyn Store> { Arc::new(SqliteStore::open(&path).unwrap()) };
    let notifier = Arc::new(Counting::default());

    {
        let rig = Rig::on(vec![down()], open());
        rig.probe(notifier.clone(), 3).await;
    }
    assert_eq!(notifier.attempts().len(), 1, "{:?}", notifier.attempts());

    let rig = Rig::on(vec![down()], open());
    rig.probe(notifier.clone(), 1).await;

    let attempts = notifier.attempts();
    assert_eq!(
        attempts.len(),
        2,
        "the first retry is due on the first probe after the reopen: {attempts:?}"
    );
    assert!(is_down_alarm(&attempts[1]), "{attempts:?}");
}
