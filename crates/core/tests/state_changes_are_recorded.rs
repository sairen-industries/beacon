//! The scheduler records every confirmed health change and every BEACON
//! fault edge as it happens, whatever silences or delivery do.
//!
//! Rationale: incidents and the timeline are folded from these rows, so a
//! change that was held by a silence, never alerted (out of Unknown) or
//! whose alert failed must still be recorded; a blip that never confirms
//! must not be. A failed write must never cost an alarm.
//!
//! An outage is timed from its first failing probe to its first good one
//! (row 12.6), so a change to Down and a recovery from Down are recorded at
//! the first probe of the run that confirmed them, never before the change
//! they follow. Every other change keeps the confirming probe's time.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use chrono::{DateTime, Utc};

use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetKey, TargetState,
};
use beacon_core::notify::Notifier;
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::{NewSilence, Store};
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }
}

const UNMEASURED_REASON: &str = "could not load the platform trust store";

fn unmeasured() -> Outcome {
    Outcome::Unmeasured {
        reason: UNMEASURED_REASON.into(),
    }
}

/// `sample_target` (failure 3, recovery 2) probed through `probe_once`
/// against a `FakeStore`, delivering to a `RecordingNotifier`.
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
        }
    }

    /// Probe `times` times, each in its own whole second, so a change
    /// stamped at its run's first probe cannot pass for one stamped at the
    /// probe that confirmed it. `probe_once` stamps the wall clock and the
    /// store keeps whole seconds, so this waits for the next second before
    /// every probe after the first.
    async fn probe_spaced(&self, times: usize) {
        for n in 0..times {
            if n > 0 {
                next_second().await;
            }
            self.probe(1).await;
        }
    }

    /// Seed this rig's key as confirmed `state` since `ago` before now, in
    /// whole seconds, so a change stamped at the previous change's time
    /// cannot pass for one stamped at its confirming probe.
    async fn seed(&self, state: HealthState, ago: chrono::Duration) -> DateTime<Utc> {
        let since = DateTime::from_timestamp((Utc::now() - ago).timestamp(), 0).unwrap();
        let mut seeded = TargetState::unknown(since);
        seeded.state = state;
        seeded.streak_since = Some(since);
        match state {
            HealthState::Down => {
                seeded.consecutive_failures = 3;
                seeded.outage_since = Some(since);
            }
            _ => seeded.consecutive_successes = 2,
        }
        self.store.save_state(&self.key, &seeded).await.unwrap();
        since
    }

    /// The recorded changes for this rig's key, in insertion order.
    fn changes(&self) -> Vec<RecordedChange> {
        self.fake
            .recorded_changes()
            .into_iter()
            .inspect(|row| assert_eq!(row.key, self.key, "recorded under the probed key"))
            .map(|row| row.change)
            .collect()
    }

    /// Probe `n`'s completion time (0-based), in whole seconds as stored.
    fn probe_at(&self, n: usize) -> DateTime<Utc> {
        let at = self.fake.recorded()[n].at;
        DateTime::from_timestamp(at.timestamp(), 0).unwrap()
    }
}

/// Wait until the wall clock is in a later whole second than now.
async fn next_second() {
    let into_second = u64::from(Utc::now().timestamp_subsec_nanos()).min(999_999_999);
    let wait = 1_000_000_000 - into_second + 1_000_000;
    tokio::time::sleep(std::time::Duration::from_nanos(wait)).await;
}

fn degraded() -> Outcome {
    Outcome::Degraded {
        status: 200,
        reason: Some("slow".into()),
    }
}

/// The time of every recorded change, in insertion order.
fn times(changes: &[RecordedChange]) -> Vec<DateTime<Utc>> {
    changes.iter().map(RecordedChange::at).collect()
}

fn state(
    from: HealthState,
    to: HealthState,
    reason: Option<DownReason>,
    at: DateTime<Utc>,
) -> RecordedChange {
    RecordedChange::State {
        from,
        to,
        reason,
        at,
    }
}

#[tokio::test]
async fn a_confirmed_outage_and_recovery_are_recorded() {
    let rig = Rig::new(vec![up(), down(), down(), down(), up(), up()]);
    rig.probe(6).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(1),
            ),
            state(HealthState::Down, HealthState::Up, None, rig.probe_at(4)),
        ],
        "each confirmed change, in order, at the first probe of its run"
    );
}

#[tokio::test]
async fn a_change_is_recorded_in_its_own_run_not_at_the_previous_change() {
    let rig = Rig::new(vec![down(), down(), down()]);
    let up_since = rig.seed(HealthState::Up, chrono::Duration::hours(1)).await;
    rig.probe(3).await;

    assert_eq!(
        rig.changes(),
        vec![state(
            HealthState::Up,
            HealthState::Down,
            Some(DownReason::ResponseTimeout),
            rig.probe_at(0),
        )],
        "Up -> Down is stamped at the first failure, not at the Up it ended"
    );
    assert_ne!(rig.probe_at(0), up_since, "the seed is an hour before");
}

#[tokio::test]
async fn a_recovery_is_recorded_in_its_own_run_not_at_the_outage_start() {
    let rig = Rig::new(vec![up(), up()]);
    let down_since = rig
        .seed(HealthState::Down, chrono::Duration::hours(2))
        .await;
    rig.probe(2).await;

    assert_eq!(
        rig.changes(),
        vec![state(
            HealthState::Down,
            HealthState::Up,
            None,
            rig.probe_at(0)
        )],
        "Down -> Up is stamped at the first success, not at the Down it ended"
    );
    assert_ne!(rig.probe_at(0), down_since, "the seed is two hours before");
}

#[tokio::test]
async fn changes_out_of_unknown_are_recorded_though_never_alerted() {
    let rig = Rig::new(vec![up()]);
    rig.probe(1).await;

    assert_eq!(
        rig.changes(),
        vec![state(
            HealthState::Unknown,
            HealthState::Up,
            None,
            rig.probe_at(0)
        )]
    );
    assert!(
        rig.notifier.sent().is_empty(),
        "Unknown -> Up is never alerted"
    );
}

#[tokio::test]
async fn a_blip_records_nothing() {
    let rig = Rig::new(vec![up(), down(), up()]);
    rig.probe(3).await;

    assert_eq!(
        rig.changes(),
        vec![state(
            HealthState::Unknown,
            HealthState::Up,
            None,
            rig.probe_at(0)
        )],
        "a single failure confirms nothing, so nothing beyond the first Up is recorded"
    );
}

#[tokio::test]
async fn a_change_inside_a_silence_is_still_recorded() {
    let rig = Rig::new(vec![up(), down(), down(), down()]);
    let now = Utc::now();
    rig.store
        .add_silence(&NewSilence {
            target: None,
            starts_at: now - chrono::Duration::minutes(1),
            ends_at: now + chrono::Duration::hours(1),
            reason: Some("maintenance".into()),
            created_at: now,
        })
        .await
        .unwrap();

    rig.probe(4).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(1),
            ),
        ],
        "a silence holds the alarm, not the record"
    );
    assert!(rig.notifier.sent().is_empty(), "the silence held the alarm");
}

#[tokio::test]
async fn fault_edges_are_recorded() {
    let rig = Rig::new(vec![up(), unmeasured(), unmeasured(), unmeasured(), up()]);
    rig.probe(5).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            RecordedChange::FaultOpened {
                reason: UNMEASURED_REASON.into(),
                at: rig.probe_at(3),
            },
            RecordedChange::FaultResolved {
                at: rig.probe_at(4),
            },
        ],
        "a fault opens and resolves; health never changed, so no other State row"
    );
}

#[tokio::test]
async fn a_failing_record_still_saves_state_and_alerts() {
    let rig = Rig::new(vec![up(), down(), down(), down()]);
    rig.fake.fail_record_change();

    rig.probe(4).await;

    let state = rig.store.load_state(&rig.key).await.unwrap();
    assert_eq!(state.state, HealthState::Down, "state is saved regardless");
    let sent = rig.notifier.sent();
    assert_eq!(sent.len(), 1, "the Down alarm still goes out");
    assert_eq!(
        sent[0].state_change().expect("a state change").to,
        HealthState::Down
    );
    assert!(rig.changes().is_empty(), "every write failed");
}

#[tokio::test]
async fn a_change_to_down_is_recorded_at_the_first_failing_probe() {
    let rig = Rig::new(vec![up(), down(), down(), down()]);
    rig.probe_spaced(4).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(1),
            ),
        ],
        "the outage began at the first failure, not the third that confirmed it"
    );
    assert_ne!(
        rig.probe_at(1),
        rig.probe_at(3),
        "each probe has its own second"
    );
}

#[tokio::test]
async fn a_recovery_is_recorded_at_the_first_successful_probe() {
    let rig = Rig::new(vec![up(), down(), down(), down(), up(), up()]);
    rig.probe_spaced(6).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(1),
            ),
            state(HealthState::Down, HealthState::Up, None, rig.probe_at(4)),
        ],
        "the outage ended at the first good probe, not the second that confirmed it"
    );
    assert_ne!(
        rig.probe_at(4),
        rig.probe_at(5),
        "each probe has its own second"
    );
}

/// A service that comes back slow recovers to Degraded, not Up, and that
/// recovery ends the outage just as one to Up does.
#[tokio::test]
async fn a_slow_recovery_is_recorded_at_the_first_successful_probe() {
    let rig = Rig::new(vec![up(), down(), down(), down(), degraded(), degraded()]);
    rig.probe_spaced(6).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(1),
            ),
            state(
                HealthState::Down,
                HealthState::Degraded,
                None,
                rig.probe_at(4)
            ),
        ],
        "the outage ended at the first slow success, not the second that confirmed it"
    );
    assert_ne!(
        rig.probe_at(4),
        rig.probe_at(5),
        "each probe has its own second"
    );
}

/// The recovery half of the cap. As with the outage below, `evaluate` never
/// builds a success run older than the Down it ends, but a stored row can
/// hold one, so this seeds a Down whose success run began before the Down.
#[tokio::test]
async fn a_back_dated_recovery_never_precedes_the_down_it_ends() {
    let rig = Rig::new(vec![up()]);
    let down_since =
        DateTime::from_timestamp((Utc::now() - chrono::Duration::minutes(10)).timestamp(), 0)
            .unwrap();
    let mut seeded = TargetState::unknown(down_since);
    seeded.state = HealthState::Down;
    seeded.outage_since = Some(down_since);
    seeded.consecutive_successes = 1;
    seeded.streak_since = Some(down_since - chrono::Duration::minutes(5));
    rig.store.save_state(&rig.key, &seeded).await.unwrap();

    rig.probe(1).await;

    assert_eq!(
        rig.changes(),
        vec![state(HealthState::Down, HealthState::Up, None, down_since)],
        "the recovery is capped at the Down it ends, not its run's older start"
    );
}

/// A run can be older than the change it ends. `evaluate` never builds one
/// from probes alone (any success ends a failure run), but a stored row can
/// hold one: an Unknown row is dated when it is first loaded, after the
/// probe that starts its run, and a row written by an older BEACON may say
/// anything. So this seeds an Up whose failure run began before the Up,
/// confirms the outage, then flaps Down -> Up -> Down inside the thresholds
/// before recovering and failing again.
#[tokio::test]
async fn a_back_dated_change_never_precedes_the_previous_one() {
    let rig = Rig::new(vec![
        down(), // third failure of the seeded run: Up -> Down
        up(),   // one success, under the recovery threshold
        down(), // the flap: still Down
        up(),   // first success of the recovery run
        up(),   // Down -> Up
        down(), // first failure of the next outage
        down(),
        down(), // Up -> Down
    ]);
    let up_since =
        DateTime::from_timestamp((Utc::now() - chrono::Duration::minutes(10)).timestamp(), 0)
            .unwrap();
    let mut seeded = TargetState::unknown(up_since);
    seeded.state = HealthState::Up;
    seeded.consecutive_failures = 2;
    seeded.streak_since = Some(up_since - chrono::Duration::minutes(5));
    rig.store.save_state(&rig.key, &seeded).await.unwrap();

    rig.probe_spaced(8).await;

    let changes = rig.changes();
    assert_eq!(
        changes,
        vec![
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                up_since,
            ),
            state(HealthState::Down, HealthState::Up, None, rig.probe_at(3)),
            state(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::ResponseTimeout),
                rig.probe_at(5),
            ),
        ],
        "the outage is capped at the Up it ends; the flap's lone success starts no recovery"
    );
    let at = times(&changes);
    assert!(
        at.windows(2).all(|w| w[0] <= w[1]),
        "recorded times never run backwards: {at:?}"
    );
}

#[tokio::test]
async fn unknown_to_up_and_up_degraded_keep_the_probe_time() {
    let rig = Rig::new(vec![up(), degraded(), degraded(), up(), up()]);
    rig.probe_spaced(5).await;

    assert_eq!(
        rig.changes(),
        vec![
            state(HealthState::Unknown, HealthState::Up, None, rig.probe_at(0)),
            state(
                HealthState::Up,
                HealthState::Degraded,
                None,
                rig.probe_at(2)
            ),
            state(
                HealthState::Degraded,
                HealthState::Up,
                None,
                rig.probe_at(4)
            ),
        ],
        "only an outage and its recovery are dated from their run"
    );
}
