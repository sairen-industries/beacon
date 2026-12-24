//! Every Down alert names its incident the way `/api/incidents` lists it.
//!
//! Rationale: a follow-up and an answer refer to an incident by its
//! `(key, started_at)`. The scheduler reads that start back from the
//! recorded changes (`open_incident_start`) rather than working it out from
//! state, so the alert, the diagnosis and the incident list cannot disagree:
//! not on a retry, not on an alarm a silence held, not on a Down first seen
//! from Unknown, and not on a re-Down inside an incident still open, which
//! must open no second diagnosis.
//!
//! Each case seeds the store with what earlier probes left behind, so the
//! incident started minutes before the probe that alerts. Probes in a test
//! run milliseconds apart and the store keeps whole seconds, so without the
//! seed an alert that named its own time would name the listed incident by
//! accident.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SubsecRound, Utc};
use tokio::sync::mpsc;

use beacon_core::cause::CAUSE_VERIFIER_ID;
use beacon_core::diagnosis::IncidentRef;
use beacon_core::diagnosis_host::{DiagnosisEvent, DiagnosisFeed};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetKey, TargetState,
};
use beacon_core::incidents::{incidents, IncidentKind};
use beacon_core::notify::{AlertEvent, AlertKind, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::{NewSilence, Store};
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

/// `minutes` before now, in whole seconds as the store keeps a change.
fn minutes_ago(minutes: i64) -> DateTime<Utc> {
    (Utc::now() - chrono::Duration::minutes(minutes)).trunc_subsecs(0)
}

/// Fails its first `fail_first` sends, then accepts; keeps every event it
/// was handed, accepted or not.
struct FlakyNotifier {
    fail_first: usize,
    attempts: Mutex<Vec<AlertEvent>>,
}

#[async_trait]
impl Notifier for FlakyNotifier {
    fn name(&self) -> &str {
        "flaky"
    }

    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.push(event.clone());
        if attempts.len() <= self.fail_first {
            return Err(NotifyError::Transport("flaky".into(), "503".into()));
        }
        Ok(())
    }
}

/// One availability check on `sample_target` ("api", failure 3, recovery
/// 2) probed through `probe_once`, offering to a feed the test reads.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    fake: Arc<FakeStore>,
    store: Arc<dyn Store>,
    notifiers: Vec<Arc<dyn Notifier>>,
    feed: DiagnosisFeed,
    rx: mpsc::Receiver<DiagnosisEvent>,
}

impl Rig {
    fn new(target: Target, script: Vec<Outcome>, notifier: Arc<dyn Notifier>) -> Self {
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        let fake = Arc::new(FakeStore::new());
        let (feed, rx) = DiagnosisFeed::channel(64);
        Self {
            target,
            key,
            metric: Arc::new(ScriptedMetric::new(script).availability()),
            store: fake.clone(),
            fake,
            notifiers: vec![notifier],
            feed,
            rx,
        }
    }

    async fn probe(&self, times: usize) {
        for _ in 0..times {
            probe_once(
                &self.key,
                &self.target,
                &self.metric,
                &self.store,
                &self.notifiers,
                None,
                Some(&self.feed),
            )
            .await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Leave the store as earlier probes would have: `changes` (from, to,
    /// at) recorded for this key, oldest first, and `state` as its current
    /// state.
    async fn seed(
        &self,
        changes: &[(HealthState, HealthState, DateTime<Utc>)],
        state: TargetState,
    ) {
        for &(from, to, at) in changes {
            let reason = (to == HealthState::Down).then_some(DownReason::ConnectRefused);
            self.fake
                .record_change(
                    &self.key,
                    &RecordedChange::State {
                        from,
                        to,
                        reason,
                        at,
                    },
                )
                .await
                .unwrap();
        }
        self.fake.save_state(&self.key, &state).await.unwrap();
    }

    /// The incidents `/api/incidents` would list for this key: the same fold
    /// over the same `Store::changes` rows.
    async fn listed(&self) -> Vec<IncidentRef> {
        let epoch = DateTime::<Utc>::UNIX_EPOCH;
        let rows: Vec<_> = self
            .store
            .changes(epoch)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row.key == self.key)
            .collect();
        incidents(&self.key, &rows, None, epoch, Utc::now())
            .into_iter()
            .filter(|i| i.kind == IncidentKind::Incident)
            .map(|i| IncidentRef {
                key: i.key,
                started_at: i.started_at,
            })
            .collect()
    }

    /// Every `Opened` offered so far, in order.
    fn opened(&mut self) -> Vec<(IncidentRef, bool, DateTime<Utc>)> {
        let mut out = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            if let DiagnosisEvent::Opened {
                incident,
                opened_from_unknown,
                detected_at,
                ..
            } = event
            {
                out.push((incident, opened_from_unknown, detected_at));
            }
        }
        out
    }

    /// The states this key's recorded changes went to, in order.
    fn recorded_states(&self) -> Vec<HealthState> {
        self.fake
            .recorded_changes()
            .into_iter()
            .filter(|row| row.key == self.key)
            .filter_map(|row| match row.change {
                RecordedChange::State { to, .. } => Some(to),
                _ => None,
            })
            .collect()
    }
}

fn is_down_alert(event: &AlertEvent) -> bool {
    matches!(&event.kind, AlertKind::StateChange(c) if c.to == HealthState::Down)
}

#[tokio::test]
async fn a_fresh_down_carries_the_incident_api_incidents_lists() {
    let notifier = Arc::new(RecordingNotifier::new());
    let rig = Rig::new(sample_target(), vec![down()], notifier.clone());
    // Up for an hour, with two failed probes since two minutes ago: this
    // probe's third failure confirms an outage that began at the first.
    let first_failure = minutes_ago(2);
    rig.seed(
        &[(HealthState::Unknown, HealthState::Up, minutes_ago(60))],
        TargetState {
            state: HealthState::Up,
            consecutive_failures: 2,
            streak_since: Some(first_failure),
            ..TargetState::unknown(minutes_ago(60))
        },
    )
    .await;

    rig.probe(1).await;

    let downs: Vec<AlertEvent> = notifier.sent().into_iter().filter(is_down_alert).collect();
    assert_eq!(downs.len(), 1, "{:?}", notifier.sent());
    let listed = rig.listed().await;
    assert_eq!(listed.len(), 1, "one incident: {listed:?}");
    assert_eq!(listed[0].started_at, first_failure, "{listed:?}");
    assert_eq!(downs[0].incident.as_ref(), Some(&listed[0]));
}

#[tokio::test]
async fn a_retried_down_carries_the_same_incident() {
    let flaky = Arc::new(FlakyNotifier {
        fail_first: 1,
        attempts: Mutex::new(Vec::new()),
    });
    let mut target = sample_target();
    // No cooldown: a failed alarm is retried on the next probe.
    target.alert_cooldown = Duration::ZERO;
    let mut rig = Rig::new(target, vec![down()], flaky.clone());
    // Down since five minutes ago, and its alarm then reached nobody: an
    // attempt is recorded, a delivery is not.
    let went_down = minutes_ago(5);
    rig.seed(
        &[(HealthState::Up, HealthState::Down, went_down)],
        TargetState {
            state: HealthState::Down,
            consecutive_failures: 10,
            streak_since: Some(went_down),
            outage_since: Some(went_down),
            last_alarm_attempt_at: Some(went_down),
            ..TargetState::unknown(went_down)
        },
    )
    .await;

    rig.probe(2).await;

    let attempts = flaky.attempts.lock().unwrap().clone();
    assert_eq!(
        attempts.len(),
        2,
        "the first probe's retry fails, the second's goes: {attempts:?}"
    );
    for attempt in &attempts {
        let AlertKind::StateChange(retry) = &attempt.kind else {
            panic!("not a state alert: {attempt:?}");
        };
        assert_eq!(
            (retry.from, retry.to),
            (HealthState::Down, HealthState::Down),
            "a retry: {attempt:?}"
        );
    }
    let listed = rig.listed().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].started_at, went_down, "{listed:?}");
    assert_eq!(attempts[0].incident.as_ref(), Some(&listed[0]));
    assert_eq!(attempts[1].incident.as_ref(), Some(&listed[0]));

    let mut events = Vec::new();
    while let Ok(event) = rig.rx.try_recv() {
        events.push(event);
    }
    assert_eq!(
        events.len(),
        1,
        "Delivered by the retry that went, and no Opened, as the key was already Down: {events:?}"
    );
    let DiagnosisEvent::Delivered {
        incident,
        notifiers,
        ..
    } = &events[0]
    else {
        panic!("not Delivered: {:?}", events[0]);
    };
    assert_eq!(incident, &listed[0]);
    assert_eq!(notifiers, &vec![("flaky".to_string(), None)]);
}

#[tokio::test]
async fn an_alert_held_by_a_silence_carries_it_when_released() {
    let notifier = Arc::new(RecordingNotifier::new());
    let rig = Rig::new(sample_target(), vec![down()], notifier.clone());
    // Down since five minutes ago, inside a silence that began before it.
    // A held alarm records no attempt.
    let went_down = minutes_ago(5);
    rig.seed(
        &[(HealthState::Up, HealthState::Down, went_down)],
        TargetState {
            state: HealthState::Down,
            consecutive_failures: 10,
            streak_since: Some(went_down),
            outage_since: Some(went_down),
            ..TargetState::unknown(went_down)
        },
    )
    .await;
    let silence = rig
        .fake
        .add_silence(&NewSilence {
            target: Some(rig.target.id.clone()),
            starts_at: minutes_ago(6),
            ends_at: Utc::now() + chrono::Duration::hours(1),
            reason: Some("maintenance".into()),
            created_at: minutes_ago(6),
        })
        .await
        .unwrap();

    rig.probe(1).await;
    assert!(notifier.sent().is_empty(), "the silence holds the alarm");

    rig.fake.end_silence(silence.id, Utc::now()).await.unwrap();
    rig.probe(1).await;

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "the held alarm goes out: {sent:?}");
    assert!(is_down_alert(&sent[0]));
    let listed = rig.listed().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].started_at, went_down, "{listed:?}");
    assert_eq!(sent[0].incident.as_ref(), Some(&listed[0]));
}

#[tokio::test]
async fn a_down_first_seen_from_unknown_carries_the_recorded_start() {
    let notifier = Arc::new(RecordingNotifier::new());
    let mut rig = Rig::new(sample_target(), vec![down()], notifier.clone());
    // Never confirmed, with two failed probes since two minutes ago.
    let first_failure = minutes_ago(2);
    rig.seed(
        &[],
        TargetState {
            consecutive_failures: 2,
            streak_since: Some(first_failure),
            ..TargetState::unknown(minutes_ago(3))
        },
    )
    .await;

    rig.probe(1).await;

    let recorded: Vec<DateTime<Utc>> = rig
        .fake
        .recorded_changes()
        .into_iter()
        .filter_map(|row| match row.change {
            RecordedChange::State {
                from: HealthState::Unknown,
                to: HealthState::Down,
                at,
                ..
            } => Some(at),
            _ => None,
        })
        .collect();
    assert_eq!(
        recorded,
        vec![first_failure],
        "one change from Unknown to Down, at the first failure"
    );
    let expected = IncidentRef {
        key: rig.key.clone(),
        started_at: recorded[0],
    };

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].incident.as_ref(), Some(&expected));
    assert_eq!(rig.listed().await, vec![expected.clone()]);
    let opened = rig.opened();
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0].0, expected);
    assert!(opened[0].1, "opened from Unknown");
}

#[tokio::test]
async fn a_re_down_inside_an_open_incident_opens_no_second_diagnosis() {
    let notifier = Arc::new(RecordingNotifier::new());
    let mut target = sample_target();
    // No cooldown, so the re-Down's alarm goes out and its incident can be
    // checked; deferring it is another test's concern.
    target.alert_cooldown = Duration::ZERO;
    let mut rig = Rig::new(target, vec![down()], notifier.clone());
    // Down ten minutes ago, Degraded five minutes ago: the incident is still
    // open, as `/api/incidents` folds it.
    let went_down = minutes_ago(10);
    let degraded_at = minutes_ago(5);
    rig.seed(
        &[
            (HealthState::Up, HealthState::Down, went_down),
            (HealthState::Down, HealthState::Degraded, degraded_at),
        ],
        TargetState {
            state: HealthState::Degraded,
            consecutive_successes: 10,
            streak_since: Some(degraded_at),
            outage_since: Some(went_down),
            last_alert_at: Some(degraded_at),
            last_alarm_attempt_at: Some(went_down),
            ..TargetState::unknown(degraded_at)
        },
    )
    .await;

    rig.probe(3).await;

    assert_eq!(
        rig.recorded_states(),
        vec![HealthState::Down, HealthState::Degraded, HealthState::Down],
        "Down, then Degraded, then Down again"
    );
    let listed = rig.listed().await;
    assert_eq!(listed.len(), 1, "one incident spans them: {listed:?}");
    assert_eq!(listed[0].started_at, went_down, "{listed:?}");

    // The host acts on an `Opened` only when `open_diagnosis` creates its
    // row, which it does once per `IncidentRef`. The first Down's offer is
    // not in this store (it predates the feed, or a full queue dropped it),
    // so the re-Down's offer is the one acted on, and it must name the
    // incident that began ten minutes ago, not a new one beginning now.
    let opened = rig.opened();
    assert!(!opened.is_empty(), "the re-Down was offered for diagnosis");
    let mut acted_on = Vec::new();
    for (incident, _, detected_at) in &opened {
        if rig
            .fake
            .open_diagnosis(incident, CAUSE_VERIFIER_ID, *detected_at)
            .await
            .unwrap()
        {
            acted_on.push(incident.clone());
        }
    }
    assert_eq!(
        acted_on, listed,
        "one diagnosis, for the listed incident: {opened:?}"
    );

    let downs: Vec<AlertEvent> = notifier.sent().into_iter().filter(is_down_alert).collect();
    assert_eq!(downs.len(), 1, "{:?}", notifier.sent());
    assert_eq!(downs[0].incident.as_ref(), Some(&listed[0]));
}
