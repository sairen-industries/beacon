//! A persistent inability to measure is announced as BEACON's problem, never
//! as the site's, with the same delivery discipline as an outage alarm.
//!
//! Rationale (row 1.2): until this slice a BEACON-side failure could only be
//! reported as the site being down (a false page) or up (a missed alarm).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey, TargetState};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::state::{FaultChange, StateChange};
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn unmeasured() -> Outcome {
    Outcome::Unmeasured {
        reason: "could not load the platform trust store".into(),
    }
}

/// Records every attempt and fails the ones `fails` picks (1-based).
struct FlakyNotifier {
    fails: Box<dyn Fn(usize) -> bool + Send + Sync>,
    attempts: Mutex<Vec<AlertEvent>>,
}

impl FlakyNotifier {
    /// Fails the first `failures` attempts.
    fn new(failures: usize) -> Self {
        Self {
            fails: Box::new(move |n| n <= failures),
            attempts: Mutex::new(Vec::new()),
        }
    }
    /// Fails only the `nth` attempt.
    fn failing_only(nth: usize) -> Self {
        Self {
            fails: Box::new(move |n| n == nth),
            attempts: Mutex::new(Vec::new()),
        }
    }
    fn attempts(&self) -> Vec<AlertEvent> {
        self.attempts.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Notifier for FlakyNotifier {
    fn name(&self) -> &str {
        "flaky"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.push(event.clone());
        if (self.fails)(attempts.len()) {
            Err(NotifyError::Transport(
                "flaky".into(),
                "endpoint unreachable".into(),
            ))
        } else {
            Ok(())
        }
    }
}

/// Probe `target` once per scripted outcome, delivering to `notifier`.
async fn run(target: &Target, script: Vec<Outcome>, notifier: Arc<dyn Notifier>) {
    let key = TargetKey::new(target.id.clone(), "web-vitals", "tls");
    let steps = script.len();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(script).with_id("tls"));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers = vec![notifier];
    for _ in 0..steps {
        probe_once(&key, target, &metric, &store, &notifiers, None, None).await;
    }
}

#[tokio::test]
async fn persistent_unmeasured_sends_one_fault_opening_and_no_state_alert() {
    let notifier = Arc::new(RecordingNotifier::new());
    let mut script = vec![Outcome::Up { status: 0 }];
    script.extend(std::iter::repeat_n(unmeasured(), 6));
    run(&sample_target(), script, notifier.clone()).await;

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "one opening, not one per probe: {sent:?}");
    assert!(
        matches!(sent[0].fault(), Some(FaultChange::Opened { .. })),
        "{sent:?}"
    );
    assert_eq!(
        (sent[0].plugin.as_str(), sent[0].metric.as_str()),
        ("web-vitals", "tls")
    );
    assert!(
        sent.iter().all(|e| e.state_change().is_none()),
        "a fault is never a state alert"
    );
}

#[tokio::test]
async fn measuring_again_sends_the_resolution() {
    let notifier = Arc::new(RecordingNotifier::new());
    run(
        &sample_target(),
        vec![
            unmeasured(),
            unmeasured(),
            unmeasured(),
            Outcome::Up { status: 0 },
        ],
        notifier.clone(),
    )
    .await;
    let kinds: Vec<_> = notifier.sent().iter().map(|e| e.fault().cloned()).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [
                Some(FaultChange::Opened { .. }),
                Some(FaultChange::Resolved { .. })
            ]
        ),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn a_failing_webhook_is_retried_at_the_cooldown_pace_not_every_probe() {
    let notifier = Arc::new(FlakyNotifier::new(usize::MAX));
    run(
        &sample_target(),
        std::iter::repeat_n(unmeasured(), 10).collect(),
        notifier.clone(),
    )
    .await;
    assert_eq!(
        notifier.attempts().len(),
        1,
        "inside the 15m cooldown, one attempt only"
    );

    let notifier = Arc::new(FlakyNotifier::new(1));
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    run(
        &target,
        std::iter::repeat_n(unmeasured(), 5).collect(),
        notifier.clone(),
    )
    .await;
    let attempts = notifier.attempts();
    assert_eq!(
        attempts.len(),
        2,
        "one failed attempt, one retry that lands, then silence: {attempts:?}"
    );
    assert!(attempts
        .iter()
        .all(|e| matches!(e.fault(), Some(FaultChange::Opened { .. }))));
}

/// The `last_confirmed` of every fault opening in `events`, in order.
fn openings_last_confirmed(events: &[AlertEvent]) -> Vec<HealthState> {
    events
        .iter()
        .filter_map(|e| match e.fault() {
            Some(FaultChange::Opened { last_confirmed, .. }) => Some(*last_confirmed),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_fault_opening_carries_the_last_confirmed_state() {
    // During a confirmed outage the opening says Down, never an all-clear.
    let notifier = Arc::new(RecordingNotifier::new());
    let down = || Outcome::Down {
        reason: DownReason::ResponseTimeout,
    };
    let mut script = vec![down(), down(), down()];
    script.extend(std::iter::repeat_n(unmeasured(), 3));
    run(&sample_target(), script, notifier.clone()).await;
    assert_eq!(
        openings_last_confirmed(&notifier.sent()),
        vec![HealthState::Down],
        "{:?}",
        notifier.sent()
    );

    // Before anything was confirmed, the opening says so.
    let notifier = Arc::new(RecordingNotifier::new());
    run(
        &sample_target(),
        std::iter::repeat_n(unmeasured(), 3).collect(),
        notifier.clone(),
    )
    .await;
    assert_eq!(
        openings_last_confirmed(&notifier.sent()),
        vec![HealthState::Unknown]
    );
}

#[tokio::test]
async fn a_retried_fault_opening_still_carries_the_last_confirmed_state() {
    let notifier = Arc::new(FlakyNotifier::new(1));
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    let mut script = vec![Outcome::Up { status: 0 }];
    script.extend(std::iter::repeat_n(unmeasured(), 4));
    run(&target, script, notifier.clone()).await;
    assert_eq!(
        openings_last_confirmed(&notifier.attempts()),
        vec![HealthState::Up, HealthState::Up],
        "the failed opening, then its retry: {:?}",
        notifier.attempts()
    );
}

#[tokio::test]
async fn a_resolution_is_not_sent_for_an_opening_nobody_received() {
    let notifier = Arc::new(FlakyNotifier::new(usize::MAX));
    run(
        &sample_target(),
        vec![
            unmeasured(),
            unmeasured(),
            unmeasured(),
            Outcome::Up { status: 0 },
        ],
        notifier.clone(),
    )
    .await;
    let attempts = notifier.attempts();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(matches!(
        attempts[0].fault(),
        Some(FaultChange::Opened { .. })
    ));
}

/// Every state alert in `events`, in order.
fn state_changes(events: &[AlertEvent]) -> Vec<StateChange> {
    events
        .iter()
        .filter_map(|e| e.state_change().cloned())
        .collect()
}

#[tokio::test]
async fn an_unmeasured_probe_retries_an_undelivered_down_alert_with_the_stored_reason() {
    let notifier = Arc::new(FlakyNotifier::new(1));
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    let refused = || Outcome::Down {
        reason: DownReason::ConnectRefused,
    };
    run(
        &target,
        vec![
            refused(),
            refused(),
            Outcome::Down {
                reason: DownReason::ResponseTimeout,
            },
            unmeasured(),
        ],
        notifier.clone(),
    )
    .await;

    let alarms = state_changes(&notifier.attempts());
    assert_eq!(
        alarms.len(),
        2,
        "the failed Down alarm, then its retry on the unmeasured probe: {alarms:?}"
    );
    assert_eq!(alarms[1].to, HealthState::Down);
    assert_eq!(
        alarms[1].reason,
        Some(DownReason::ResponseTimeout),
        "the retry carries the latest stored Down probe's reason"
    );
}

#[tokio::test]
async fn a_later_outage_whose_alarm_failed_is_retried_while_unmeasured() {
    // Outage 1's alarm and its recovery are delivered, so `last_alert_at` is
    // set. Outage 2's alarm (the third send) fails, then BEACON can no longer
    // measure: the alarm must still be retried, with outage 2's reason.
    let notifier = Arc::new(FlakyNotifier::failing_only(3));
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    let refused = || Outcome::Down {
        reason: DownReason::ConnectRefused,
    };
    let up = || Outcome::Up { status: 200 };
    run(
        &target,
        vec![
            refused(),
            refused(),
            refused(),
            up(),
            up(),
            refused(),
            refused(),
            Outcome::Down {
                reason: DownReason::ResponseTimeout,
            },
            unmeasured(),
            unmeasured(),
        ],
        notifier.clone(),
    )
    .await;

    let alarms = state_changes(&notifier.attempts());
    assert_eq!(
        alarms.len(),
        4,
        "outage 1, its recovery, outage 2's failed alarm, then one retry: {alarms:?}"
    );
    assert_eq!(alarms[2].to, HealthState::Down);
    assert_eq!(alarms[3].to, HealthState::Down);
    assert_eq!(
        alarms[3].reason,
        Some(DownReason::ResponseTimeout),
        "the retry carries outage 2's latest stored Down reason"
    );
}

#[tokio::test]
async fn a_down_retry_during_unmeasured_probes_keeps_the_back_off() {
    // A Down outage confirmed 10 minutes ago whose alarm was last attempted
    // 2 minutes ago (trying for 8) is not due again for 6 more minutes: a
    // broken webhook does not see it on any of the unmeasured probes that
    // follow.
    let target = sample_target(); // alert_cooldown = 900s
    let key = TargetKey::new(target.id.clone(), "web-vitals", "tls");
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let now = chrono::Utc::now();
    let mut state = TargetState::unknown(now - chrono::Duration::minutes(10));
    state.state = HealthState::Down;
    state.consecutive_failures = 3;
    state.streak_since = Some(state.since - chrono::Duration::minutes(1));
    state.outage_since = state.streak_since;
    state.last_alarm_attempt_at = Some(now - chrono::Duration::minutes(2));
    store.save_state(&key, &state).await.unwrap();

    let notifier = Arc::new(FlakyNotifier::new(usize::MAX));
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![unmeasured()]).with_id("tls"));
    const PROBES: usize = 6;
    for _ in 0..PROBES {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let attempts = notifier.attempts();
    assert!(
        attempts.len() < PROBES,
        "a broken webhook was attempted {} times in {PROBES} probes: {attempts:?}",
        attempts.len()
    );
    assert_eq!(state_changes(&attempts).len(), 0, "{attempts:?}");
}

#[tokio::test]
async fn a_down_retry_with_no_stored_down_probe_goes_out_without_a_reason() {
    let target = {
        let mut t = sample_target();
        t.alert_cooldown = Duration::ZERO;
        t
    };
    let key = TargetKey::new(target.id.clone(), "web-vitals", "tls");
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    // A confirmed, never-announced outage whose Down rows are gone.
    let mut state = TargetState::unknown(chrono::Utc::now());
    state.state = HealthState::Down;
    store.save_state(&key, &state).await.unwrap();

    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![unmeasured()]).with_id("tls"));
    probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;

    let alarms = state_changes(&notifier.sent());
    assert_eq!(
        alarms.len(),
        1,
        "a reasonless Down alarm beats no alarm: {alarms:?}"
    );
    assert_eq!(alarms[0].to, HealthState::Down);
    assert_eq!(alarms[0].reason, None);
}

/// A still-Down key whose alarm failed is retried on the next probe even when
/// that probe measures Up (recovery needs `recovery_threshold` successes). The
/// retry must still say why the site is down: the stored reason is right
/// there, and `StateChange.reason` promises one whenever `to` is `Down`.
#[tokio::test]
async fn a_down_retry_on_a_measured_up_probe_carries_the_stored_reason() {
    let notifier = Arc::new(FlakyNotifier::new(1));
    let mut target = sample_target();
    target.failure_threshold = 2;
    target.recovery_threshold = 3;
    target.alert_cooldown = Duration::ZERO;
    let dns = || Outcome::Down {
        reason: DownReason::Dns,
    };
    run(
        &target,
        vec![dns(), dns(), Outcome::Up { status: 0 }],
        notifier.clone(),
    )
    .await;

    let changes = state_changes(&notifier.attempts());
    assert_eq!(
        changes.len(),
        2,
        "the failed alarm, then its retry: {changes:?}"
    );
    assert_eq!(changes[1].to, HealthState::Down);
    assert_eq!(
        changes[1].reason,
        Some(DownReason::Dns),
        "a retried Down alarm says why the site is down"
    );
}

#[tokio::test]
async fn an_undelivered_down_alarm_is_retried_on_a_skipped_probe_with_the_stored_reason() {
    let notifier = Arc::new(FlakyNotifier::new(1));
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    let dns = || Outcome::Down {
        reason: DownReason::Dns,
    };
    let skipped = Outcome::Skipped {
        reason: "no response: connection refused".into(),
    };
    run(
        &target,
        vec![dns(), dns(), dns(), skipped],
        notifier.clone(),
    )
    .await;

    let changes = state_changes(&notifier.attempts());
    assert_eq!(
        changes.len(),
        2,
        "the failed alarm, then its retry on the skipped probe: {changes:?}"
    );
    assert_eq!(changes[1].reason, Some(DownReason::Dns));
}
