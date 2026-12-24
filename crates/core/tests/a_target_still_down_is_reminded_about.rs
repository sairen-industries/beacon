//! A Down alert that was delivered but missed is repeated while the check
//! stays down, and only then.
//!
//! Rationale (roadmap row 5.7, the re-notify half): a phone on silent must
//! not turn one missed alert into an outage nobody is working on. With
//! `remind_every` set, a check that is confirmed Down and whose Down alarm
//! was delivered is reminded about each time that long has passed since the
//! last notification about the outage, until it recovers. A reminder is
//! never the first news of an outage and never the last: the first Down
//! alarm, its retry, the cooldown, the silence rules and the recovery are
//! exactly what they are with reminders off, and a reminder writes only its
//! own two stored times.
//!
//! Each case seeds the store with what earlier probes left behind, as
//! `alerts_on_sustained_failure.rs` does, so an outage is hours old on the
//! probe that reminds.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SubsecRound, Utc};

use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, RecordedChange, Target, TargetId, TargetKey,
    TargetState,
};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{NewSilence, Silence, Store};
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

fn unmeasured() -> Outcome {
    Outcome::Unmeasured {
        reason: "could not load the platform trust store".into(),
    }
}

/// `d` before now.
fn ago(d: Duration) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::from_std(d).unwrap()
}

/// An outage that was announced: confirmed Down `down_for` ago, a minute
/// after its first failed probe, with its alarm delivered `alerted_ago` ago.
fn announced(down_for: Duration, alerted_ago: Duration) -> TargetState {
    let now = Utc::now();
    let since = now - chrono::Duration::from_std(down_for).unwrap();
    let alerted = now - chrono::Duration::from_std(alerted_ago).unwrap();
    let first_failure = since - chrono::Duration::minutes(1);
    TargetState {
        state: HealthState::Down,
        consecutive_failures: 3,
        streak_since: Some(first_failure),
        outage_since: Some(first_failure),
        last_alert_at: Some(alerted),
        last_alarm_attempt_at: Some(alerted),
        ..TargetState::unknown(since)
    }
}

/// `state` with a reminder delivered `reminded_ago` ago.
fn reminded(mut state: TargetState, reminded_ago: Duration) -> TargetState {
    state.last_reminder_at = Some(ago(reminded_ago));
    state.last_reminder_attempt_at = state.last_reminder_at;
    state
}

/// One check of `sample_target` ("api", failure 3, recovery 2, cooldown 15
/// minutes) probed through `probe_once` against a `FakeStore`, delivering to
/// a `RecordingNotifier`. Its script is all Down unless a test says
/// otherwise.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    fake: Arc<FakeStore>,
    store: Arc<dyn Store>,
    notifier: Arc<RecordingNotifier>,
}

impl Rig {
    /// All Down, reminding every `remind_every`.
    fn reminding(remind_every: Duration) -> Self {
        Self::new(vec![down()], Some(remind_every))
    }

    fn new(script: Vec<Outcome>, remind_every: Option<Duration>) -> Self {
        Self::with_metric(ScriptedMetric::new(script), remind_every)
    }

    fn with_metric(metric: ScriptedMetric, remind_every: Option<Duration>) -> Self {
        let mut target = sample_target();
        target.remind_every = remind_every;
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        let fake = Arc::new(FakeStore::new());
        Self {
            target,
            key,
            metric: Arc::new(metric),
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
        self.probe_to(&notifiers, times).await;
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

    fn sent(&self) -> Vec<AlertEvent> {
        self.notifier.sent()
    }

    async fn state(&self) -> TargetState {
        self.fake.load_state(&self.key).await.unwrap()
    }

    /// A silence on this target from now for an hour.
    async fn silence_for_an_hour(&self) -> Silence {
        let now = Utc::now();
        self.fake
            .add_silence(&NewSilence {
                target: Some(self.target.id.clone()),
                starts_at: now,
                ends_at: now + chrono::Duration::hours(1),
                reason: Some("maintenance".into()),
                created_at: now,
            })
            .await
            .unwrap()
    }

    /// A silence on this target ending about 250 ms from now.
    ///
    /// The store keeps whole seconds, so the end must be a whole second: this
    /// waits until the next whole second at least 250 ms away is 250 ms off,
    /// then silences from now until it.
    async fn silence_ending_soon(&self) -> Silence {
        let lead = chrono::Duration::milliseconds(250);
        let now = Utc::now();
        let mut end = DateTime::from_timestamp(now.timestamp() + 1, 0).unwrap();
        if end - now < lead {
            end += chrono::Duration::seconds(1);
        }
        if let Ok(wait) = (end - lead - now).to_std() {
            tokio::time::sleep(wait).await;
        }
        let now = Utc::now();
        let silence = self
            .fake
            .add_silence(&NewSilence {
                target: Some(self.target.id.clone()),
                starts_at: now,
                ends_at: end,
                reason: None,
                created_at: now,
            })
            .await
            .unwrap();
        assert!(
            self.fake
                .active_silence(&self.target.id, Utc::now())
                .await
                .unwrap()
                .is_some(),
            "the silence is running"
        );
        silence
    }
}

/// Sleep until 100 ms after `silence` ends.
async fn outlive(silence: &Silence) {
    let past = silence.ends_at + chrono::Duration::milliseconds(100);
    if let Ok(wait) = (past - Utc::now()).to_std() {
        tokio::time::sleep(wait).await;
    }
}

fn is_reminder(event: &AlertEvent) -> bool {
    event.reminder().is_some()
}

/// A Down state alert: fresh (`from` another state) or retried (`from` Down).
fn is_down_alarm(event: &AlertEvent) -> bool {
    event
        .state_change()
        .is_some_and(|c| c.to == HealthState::Down)
}

/// Whether `at` is within ten seconds before now.
fn just_now(at: Option<DateTime<Utc>>) -> bool {
    at.is_some_and(|at| {
        let age = Utc::now() - at;
        age >= chrono::Duration::zero() && age < chrono::Duration::seconds(10)
    })
}

#[tokio::test]
async fn a_target_still_down_is_reminded_about_once_the_interval_has_passed() {
    let rig = Rig::reminding(HOUR);
    let seeded = announced(2 * HOUR, 2 * HOUR);
    rig.seed(&seeded).await;

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "exactly one message: {sent:?}");
    let reminder = sent[0].reminder().expect("a reminder");
    assert_eq!(reminder.reason, Some(DownReason::ConnectRefused));
    assert_eq!(
        Some(reminder.down_since),
        seeded.outage_since,
        "timed from the outage's first failed probe"
    );
    assert!(
        reminder.down_for >= 2 * HOUR + MINUTE
            && reminder.down_for < 2 * HOUR + MINUTE + Duration::from_secs(10),
        "down for {:?}",
        reminder.down_for
    );
    assert!(
        sent[0]
            .headline
            .starts_with("Reminder: api: uptime is down: connection refused (down for 2h 1m"),
        "{}",
        sent[0].headline
    );
    assert_eq!(sent[0].outage, None, "nothing has ended");

    let state = rig.state().await;
    assert!(just_now(state.last_reminder_at), "{state:?}");
    assert!(just_now(state.last_reminder_attempt_at), "{state:?}");
}

/// Positive control: an outage younger than the interval is left alone.
#[tokio::test]
async fn no_reminder_before_the_interval_has_passed() {
    let rig = Rig::reminding(HOUR);
    rig.seed(&announced(59 * MINUTE, 59 * MINUTE)).await;

    rig.probe(3).await;

    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
}

/// A database that can be read but not written (a full disk, a read-only
/// mount) cannot record that a reminder went out, so every probe would find
/// the same one due and send it again. With reminders off that state sends
/// nothing. A reminder is never an outage's first news, so one that cannot
/// be recorded is not sent.
#[tokio::test]
async fn a_reminder_that_cannot_be_recorded_is_not_sent() {
    let rig = Rig::reminding(HOUR);
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;
    rig.fake.fail_save_state();

    rig.probe(3).await;

    assert!(
        rig.sent().is_empty(),
        "a store that cannot write must not turn one due reminder into one per probe: {:?}",
        rig.sent()
    );
}

/// `remind_every` is read as any duration the file can say, and chrono
/// cannot hold all of them. An interval too long to compare against has
/// never passed: it must not read as one that always has.
#[tokio::test]
async fn an_interval_too_long_to_measure_never_reminds() {
    let rig = Rig::reminding(Duration::from_secs(u64::MAX));
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;

    rig.probe(3).await;

    assert!(
        rig.sent().is_empty(),
        "an interval of 584 billion years must not remind on every probe: {:?}",
        rig.sent()
    );
}

#[tokio::test]
async fn the_next_reminder_counts_from_the_last_one() {
    let recent = Rig::reminding(HOUR);
    recent
        .seed(&reminded(announced(5 * HOUR, 5 * HOUR), 10 * MINUTE))
        .await;
    recent.probe(3).await;
    assert!(
        recent.sent().is_empty(),
        "reminded ten minutes ago: {:?}",
        recent.sent()
    );

    let due = Rig::reminding(HOUR);
    due.seed(&reminded(announced(5 * HOUR, 5 * HOUR), 61 * MINUTE))
        .await;
    due.probe(3).await;
    let sent = due.sent();
    assert_eq!(
        sent.len(),
        1,
        "one reminder, and the next is an hour away: {sent:?}"
    );
    assert!(is_reminder(&sent[0]), "{sent:?}");
}

/// Positive control: with no `remind_every`, nothing is sent and nothing is
/// written.
#[tokio::test]
async fn reminders_are_off_unless_set() {
    let rig = Rig::new(vec![down()], None);
    rig.seed(&announced(5 * HOUR, 5 * HOUR)).await;

    rig.probe(3).await;

    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
    let state = rig.state().await;
    assert_eq!(state.last_reminder_at, None);
    assert_eq!(state.last_reminder_attempt_at, None);
}

/// Positive controls: a reminder is for a confirmed Down whose alarm was
/// delivered, and for nothing else.
#[tokio::test]
async fn only_a_confirmed_down_is_reminded_about() {
    let long_ago = ago(5 * HOUR);
    let alerted = |state: HealthState| TargetState {
        state,
        last_alert_at: Some(long_ago),
        last_alarm_attempt_at: Some(long_ago),
        ..TargetState::unknown(long_ago)
    };

    let degraded = Rig::new(
        vec![Outcome::Degraded {
            status: 200,
            reason: None,
        }],
        Some(HOUR),
    );
    degraded.seed(&alerted(HealthState::Degraded)).await;
    degraded.probe(3).await;
    assert_eq!(degraded.state().await.state, HealthState::Degraded);
    assert!(
        degraded.sent().is_empty(),
        "Degraded: {:?}",
        degraded.sent()
    );

    // A heartbeat waiting for its first check-in: Unknown, with nothing to
    // measure yet.
    let waiting = Rig::new(
        vec![Outcome::Skipped {
            reason: "waiting for the first check-in".into(),
        }],
        Some(HOUR),
    );
    waiting.seed(&alerted(HealthState::Unknown)).await;
    waiting.probe(3).await;
    assert_eq!(waiting.state().await.state, HealthState::Unknown);
    assert!(waiting.sent().is_empty(), "waiting: {:?}", waiting.sent());

    // BEACON's own fault, open and announced, on a site last confirmed Up.
    let faulty = Rig::new(vec![unmeasured()], Some(HOUR));
    faulty
        .seed(&TargetState {
            consecutive_unmeasured: 3,
            fault_since: Some(long_ago),
            last_fault_alert_at: Some(long_ago),
            last_fault_attempt_at: Some(long_ago),
            ..alerted(HealthState::Up)
        })
        .await;
    faulty.probe(3).await;
    assert!(faulty.state().await.fault_since.is_some(), "still at fault");
    assert!(
        faulty.sent().is_empty(),
        "a BEACON fault alert is never repeated: {:?}",
        faulty.sent()
    );

    // Down, but its alarm reached nobody: the retry of that alarm goes out,
    // as a state change, and no reminder with it or after it.
    let unannounced = Rig::reminding(HOUR);
    unannounced
        .seed(&TargetState {
            last_alert_at: None,
            last_alarm_attempt_at: Some(ago(16 * MINUTE)),
            ..announced(5 * HOUR, 5 * HOUR)
        })
        .await;
    unannounced.probe(3).await;
    let sent = unannounced.sent();
    assert_eq!(sent.len(), 1, "the retried alarm alone: {sent:?}");
    let retry = sent[0].state_change().expect("a state change");
    assert_eq!(
        (retry.from, retry.to),
        (HealthState::Down, HealthState::Down)
    );
}

/// Review Focus 3, positive control: "still down" is never said beside a
/// probe that succeeded.
#[tokio::test]
async fn a_probe_that_succeeds_is_not_reminded_about() {
    let rig = Rig::new(vec![up()], Some(HOUR));
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;

    rig.probe(1).await;

    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
    assert_eq!(
        rig.state().await.state,
        HealthState::Down,
        "one success is short of the recovery threshold"
    );
}

/// Review Focus 3: BEACON cannot measure, the outage is still confirmed, and
/// the operator has not been told it is over.
#[tokio::test]
async fn an_unmeasured_probe_still_reminds_with_the_last_stored_reason() {
    let rig = Rig::with_metric(
        ScriptedMetric::new(vec![unmeasured()]).with_samples(vec![("latency_ms", 12.0)]),
        Some(HOUR),
    );
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;
    rig.fake
        .record(&ProbeResult {
            key: rig.key.clone(),
            at: ago(10 * MINUTE),
            outcome: Outcome::Down {
                reason: DownReason::ResponseTimeout,
            },
            latency: None,
            samples: vec![],
        })
        .await
        .unwrap();

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let reminder = sent[0].reminder().expect("a reminder");
    assert_eq!(
        reminder.reason,
        Some(DownReason::ResponseTimeout),
        "the latest stored Down probe's reason"
    );
    assert!(
        sent[0].samples.is_empty(),
        "an unmeasured probe measured nothing that explains the outage: {:?}",
        sent[0].samples
    );
    assert!(
        sent[0]
            .headline
            .starts_with("Reminder: api: uptime is down: response timed out (down for 2h 1m"),
        "{}",
        sent[0].headline
    );
}

#[tokio::test]
async fn reminders_stop_when_the_target_recovers() {
    let rig = Rig::new(
        vec![down(), up(), up(), up(), up()],
        Some(Duration::from_millis(1)),
    );
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;

    rig.probe(5).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 2, "a reminder, then the recovery: {sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
    let recovery = sent[1].state_change().expect("a state change");
    assert_eq!(
        (recovery.from, recovery.to),
        (HealthState::Down, HealthState::Up)
    );
    assert!(sent[1].outage.is_some(), "the recovery says how long");
}

/// Refuses every send, and keeps what it was handed.
#[derive(Default)]
struct RefusingNotifier {
    attempts: Mutex<Vec<AlertEvent>>,
}

#[async_trait]
impl Notifier for RefusingNotifier {
    fn name(&self) -> &str {
        "refusing"
    }

    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        self.attempts.lock().unwrap().push(event.clone());
        Err(NotifyError::Transport("refusing".into(), "503".into()))
    }
}

#[tokio::test]
async fn a_reminder_that_fails_to_deliver_is_retried_at_the_cooldown_pace() {
    let rig = Rig::reminding(HOUR);
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;
    let refusing = Arc::new(RefusingNotifier::default());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![refusing.clone()];

    rig.probe_to(&notifiers, 5).await;

    let attempts = refusing.attempts.lock().unwrap().clone();
    assert_eq!(
        attempts.len(),
        1,
        "one attempt, not one per probe: {attempts:?}"
    );
    assert!(is_reminder(&attempts[0]), "{attempts:?}");
    let state = rig.state().await;
    assert_eq!(
        state.last_reminder_at, None,
        "a reminder nobody received is not recorded as delivered"
    );
    assert!(just_now(state.last_reminder_attempt_at), "{state:?}");

    // Sixteen minutes after a failed attempt, past the 15-minute cooldown,
    // it is tried again.
    let later = Rig::reminding(HOUR);
    later
        .seed(&TargetState {
            last_reminder_at: None,
            last_reminder_attempt_at: Some(ago(16 * MINUTE)),
            ..announced(2 * HOUR, 2 * HOUR)
        })
        .await;
    later.probe(1).await;
    let sent = later.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
}

/// Decision D2: the cooldown paces the retry of a failed reminder and
/// nothing else about reminders.
#[tokio::test]
async fn the_cooldown_does_not_hold_a_reminder_back() {
    let mut rig = Rig::reminding(5 * MINUTE);
    rig.target.alert_cooldown = HOUR;
    rig.seed(&reminded(announced(30 * MINUTE, 30 * MINUTE), 6 * MINUTE))
        .await;

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
}

/// Review Focus 4: reminder times left over from an earlier outage belong
/// to that outage.
#[tokio::test]
async fn an_earlier_outages_failed_reminder_does_not_hold_this_ones_back() {
    let mut rig = Rig::reminding(5 * MINUTE);
    rig.target.alert_cooldown = HOUR;
    rig.seed(&TargetState {
        last_reminder_at: None,
        last_reminder_attempt_at: Some(ago(8 * MINUTE)),
        ..announced(6 * MINUTE, 6 * MINUTE)
    })
    .await;

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
}

/// Positive control: a held reminder records nothing, so nothing paces it
/// once the silence ends.
#[tokio::test]
async fn a_reminder_inside_a_silence_is_held_and_leaves_no_trace() {
    let rig = Rig::reminding(HOUR);
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;
    rig.silence_for_an_hour().await;

    rig.probe(3).await;

    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
    let state = rig.state().await;
    assert_eq!(state.last_reminder_at, None);
    assert_eq!(state.last_reminder_attempt_at, None);
}

/// Review Focus 1: an outage announced before the silence gets exactly one
/// reminder once it ends.
#[tokio::test]
async fn a_held_reminder_goes_out_once_after_the_silence_ends() {
    let rig = Rig::reminding(HOUR);
    rig.seed(&announced(2 * HOUR, 2 * HOUR)).await;
    let silence = rig.silence_ending_soon().await;

    rig.probe(2).await;
    assert!(
        rig.sent().is_empty(),
        "held while the silence runs: {:?}",
        rig.sent()
    );

    outlive(&silence).await;
    rig.probe(3).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "exactly one reminder: {sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
}

/// Review Focus 1: an outage nobody heard of gets its held Down alarm when
/// the silence ends, alone. Its first reminder is a later probe's.
#[tokio::test]
async fn a_silence_ending_sends_the_held_alarm_and_no_reminder_with_it() {
    let rig = Rig::reminding(Duration::from_millis(1));
    let silence = rig.silence_ending_soon().await;

    rig.probe(3).await;
    assert_eq!(rig.state().await.state, HealthState::Down);
    assert!(
        rig.sent().is_empty(),
        "held while the silence runs: {:?}",
        rig.sent()
    );

    outlive(&silence).await;
    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "the held alarm alone: {sent:?}");
    assert!(is_down_alarm(&sent[0]), "{sent:?}");

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 2, "then the first reminder: {sent:?}");
    assert!(is_reminder(&sent[1]), "{sent:?}");
}

/// Everything about a message that is not a reminder, with the probe it
/// went out on.
#[derive(Debug, PartialEq)]
struct Noted {
    probe: usize,
    headline: String,
    from: HealthState,
    to: HealthState,
    reason: Option<DownReason>,
    samples: Vec<(String, f64)>,
    has_outage: bool,
    has_incident: bool,
}

/// What one outage looked like: every message that is not a reminder, how
/// many reminders went with them, and the alarm's two stored times read just
/// after the alarm and again after the last Down probe.
struct Outage {
    noted: Vec<Noted>,
    reminders: usize,
    alarm_times_after_the_alarm: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
    alarm_times_after_the_last_down: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
}

/// Probe 0 and 1 are Up, 2 to 8 Down (confirmed at 4), 9 to 11 Up
/// (recovered at 10).
async fn one_outage(remind_every: Option<Duration>) -> Outage {
    let mut script = vec![up(), up()];
    script.extend(std::iter::repeat_with(down).take(7));
    script.extend([up(), up(), up()]);
    let probes = script.len();
    let rig = Rig::with_metric(
        ScriptedMetric::new(script).with_samples(vec![("latency_ms", 12.0)]),
        remind_every,
    );

    let mut outage = Outage {
        noted: Vec::new(),
        reminders: 0,
        alarm_times_after_the_alarm: (None, None),
        alarm_times_after_the_last_down: (None, None),
    };
    let mut seen = 0;
    for probe in 0..probes {
        rig.probe(1).await;
        let sent = rig.sent();
        for event in &sent[seen..] {
            if is_reminder(event) {
                outage.reminders += 1;
                continue;
            }
            let change = event.state_change().expect("a state change");
            outage.noted.push(Noted {
                probe,
                headline: event.headline.clone(),
                from: change.from,
                to: change.to,
                reason: change.reason.clone(),
                samples: event.samples.clone(),
                has_outage: event.outage.is_some(),
                has_incident: event.incident.is_some(),
            });
        }
        seen = sent.len();
        let state = rig.state().await;
        let alarm_times = (state.last_alert_at, state.last_alarm_attempt_at);
        if probe == 4 {
            outage.alarm_times_after_the_alarm = alarm_times;
        }
        if probe == 8 {
            outage.alarm_times_after_the_last_down = alarm_times;
        }
    }
    outage
}

/// Ruling 4: the first Down alert and the recovery are untouched by
/// reminders: the same probes, the same content.
#[tokio::test]
async fn the_first_alarm_and_the_recovery_are_the_same_with_reminders_on() {
    let off = one_outage(None).await;
    let on = one_outage(Some(Duration::from_millis(1))).await;

    assert_eq!(off.reminders, 0);
    assert_eq!(
        off.noted.iter().map(|n| n.probe).collect::<Vec<_>>(),
        vec![4, 10],
        "the alarm on the confirming probe, the recovery on its own: {:?}",
        off.noted
    );
    assert_eq!(off.noted, on.noted);
    assert!(
        on.reminders >= 1,
        "the run with reminders on did send some: {}",
        on.reminders
    );

    assert!(on.alarm_times_after_the_alarm.0.is_some());
    assert_eq!(
        on.alarm_times_after_the_last_down, on.alarm_times_after_the_alarm,
        "a reminder never moves last_alert_at or last_alarm_attempt_at"
    );
}

/// Review Focus 2, positive control for decision D1: reminder times never
/// feed the cooldown, so a new outage's first alarm is not held back by the
/// last outage's reminders.
#[tokio::test]
async fn a_reminder_does_not_delay_the_next_outages_alarm() {
    let rig = Rig::reminding(HOUR);
    let long_ago = ago(3 * HOUR);
    rig.seed(&reminded(
        TargetState {
            state: HealthState::Up,
            last_alert_at: Some(long_ago),
            last_alarm_attempt_at: Some(long_ago),
            ..TargetState::unknown(long_ago)
        },
        MINUTE,
    ))
    .await;

    rig.probe(2).await;
    assert!(rig.sent().is_empty(), "not confirmed yet: {:?}", rig.sent());

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let alarm = sent[0].state_change().expect("a state change");
    assert_eq!((alarm.from, alarm.to), (HealthState::Up, HealthState::Down));
}

#[tokio::test]
async fn a_reminder_names_the_incident_its_alarm_named() {
    let rig = Rig::reminding(HOUR);
    let seeded = announced(2 * HOUR, 2 * HOUR);
    let first_failure = seeded.outage_since.expect("seeded");
    rig.fake
        .record_change(
            &rig.key,
            &RecordedChange::State {
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(DownReason::ConnectRefused),
                at: first_failure,
            },
        )
        .await
        .unwrap();
    rig.seed(&seeded).await;

    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
    let incident = sent[0].incident.as_ref().expect("the reminder's incident");
    assert_eq!(incident.key, rig.key);
    assert_eq!(
        incident.started_at,
        first_failure.trunc_subsecs(0),
        "the start `/api/incidents` lists, in whole seconds"
    );
}

/// One check of a target named `name`, all Down, reminding every hour,
/// over a store the test owns.
struct Check {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    notifier: Arc<RecordingNotifier>,
}

impl Check {
    fn named(name: &str) -> Self {
        let mut target = sample_target();
        target.id = TargetId(name.into());
        target.name = name.into();
        target.remind_every = Some(HOUR);
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        Self {
            target,
            key,
            metric: Arc::new(ScriptedMetric::new(vec![down()])),
            notifier: Arc::new(RecordingNotifier::new()),
        }
    }

    /// Probe once and return what that probe sent.
    async fn probe(&self, store: &Arc<dyn Store>) -> Vec<AlertEvent> {
        let before = self.notifier.sent().len();
        let notifiers: Vec<Arc<dyn Notifier>> = vec![self.notifier.clone()];
        probe_once(
            &self.key,
            &self.target,
            &self.metric,
            store,
            &notifiers,
            None,
            None,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.notifier.sent().split_off(before)
    }
}

/// Ruling 7 and Review Focus 5: what is due is read from the stored state,
/// in whole seconds, so a restart sends nothing early and forgets nothing.
#[tokio::test]
async fn reminders_survive_a_restart_without_a_burst_or_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    let open = || -> Arc<dyn Store> { Arc::new(SqliteStore::open(&path).unwrap()) };

    // `quiet` was reminded about twenty minutes ago; `due` 61 minutes ago.
    // Each alarm was delivered on the probe that confirmed Down, so
    // `last_alert_at` equals `since`.
    let quiet = Check::named("quiet");
    let due = Check::named("due");
    let quiet_state = reminded(announced(3 * HOUR, 3 * HOUR), 20 * MINUTE);
    assert_eq!(quiet_state.last_alert_at, Some(quiet_state.since));
    {
        let store = open();
        store.save_state(&quiet.key, &quiet_state).await.unwrap();
        store
            .save_state(
                &due.key,
                &reminded(announced(3 * HOUR, 3 * HOUR), 61 * MINUTE),
            )
            .await
            .unwrap();
    }

    // BEACON restarts: everything it knows is what the file holds.
    let store = open();
    let quiet_sent = [quiet.probe(&store).await, quiet.probe(&store).await].concat();
    assert!(
        quiet_sent.is_empty(),
        "no burst: a check reminded about twenty minutes ago waits: {quiet_sent:?}"
    );
    let first = due.probe(&store).await;
    assert_eq!(first.len(), 1, "no gap: due on its first probe: {first:?}");
    assert!(is_reminder(&first[0]), "{first:?}");
    let second = due.probe(&store).await;
    assert!(second.is_empty(), "and once: {second:?}");
    drop(store);

    // Whole seconds: an alarm delivered in the second the outage was
    // confirmed still counts as delivered.
    {
        let store = open();
        store
            .save_state(&quiet.key, &reminded(quiet_state.clone(), 61 * MINUTE))
            .await
            .unwrap();
    }
    let store = open();
    let sent = quiet.probe(&store).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_reminder(&sent[0]), "{sent:?}");
}
