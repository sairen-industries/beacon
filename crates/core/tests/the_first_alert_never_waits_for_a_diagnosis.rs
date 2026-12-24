//! The scheduler tells the diagnosis host about every confirmed
//! availability outage and every delivered Down alert, and the first alert
//! never waits for it.
//!
//! Rationale: the diagnosis is advisory. `probe_once` only offers events
//! through `DiagnosisFeed::offer`, which never awaits, so a host that is
//! stuck or behind can cost a follow-up but never an alert, and the alert
//! that goes out is the one BEACON sent before the host existed, apart from
//! its new `incident` field. The trigger is the recorded change to Down,
//! not the alert, so a Down the cooldown defers is still diagnosed (plan
//! deviation 5). Only availability metrics are diagnosed: a TLS certificate
//! that expired is not a crash or a stop.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use beacon_core::diagnosis::IncidentRef;
use beacon_core::diagnosis_host::{DiagnosisEvent, DiagnosisFeed};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetKey, TargetState,
};
use beacon_core::notify::{AlertEvent, AlertKind, Notifier};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

/// One target (`sample_target`: "api", failure 3) probed through
/// `probe_once` against a `FakeStore`, alerting a `RecordingNotifier`.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    fake: Arc<FakeStore>,
    store: Arc<dyn Store>,
    notifier: Arc<RecordingNotifier>,
}

impl Rig {
    /// An availability check, like the real uptime metric.
    fn uptime(script: Vec<Outcome>) -> Self {
        Self::with(
            "uptime",
            Arc::new(ScriptedMetric::new(script).availability()),
        )
    }

    /// A TLS-like check, which is not an availability check.
    fn tls(script: Vec<Outcome>) -> Self {
        Self::with("tls", Arc::new(ScriptedMetric::new(script).with_id("tls")))
    }

    fn with(metric_id: &str, metric: Arc<dyn Metric>) -> Self {
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", metric_id);
        let fake = Arc::new(FakeStore::new());
        Self {
            target,
            key,
            metric,
            store: fake.clone(),
            fake,
            notifier: Arc::new(RecordingNotifier::new()),
        }
    }

    /// Probe `times` times, each bounded so that a probe that waited on the
    /// diagnosis host fails the test instead of hanging it.
    async fn probe(&self, times: usize, diagnosis: Option<&DiagnosisFeed>) {
        let notifiers: Vec<Arc<dyn Notifier>> = vec![self.notifier.clone()];
        for _ in 0..times {
            tokio::time::timeout(
                Duration::from_secs(2),
                probe_once(
                    &self.key,
                    &self.target,
                    &self.metric,
                    &self.store,
                    &notifiers,
                    None,
                    diagnosis,
                ),
            )
            .await
            .expect("a probe waited on the diagnosis host");
        }
    }

    /// When the store recorded this key's changes to Down.
    fn recorded_downs(&self) -> Vec<chrono::DateTime<Utc>> {
        self.fake
            .recorded_changes()
            .into_iter()
            .filter(|row| row.key == self.key)
            .filter_map(|row| match row.change {
                RecordedChange::State {
                    to: HealthState::Down,
                    at,
                    ..
                } => Some(at),
                _ => None,
            })
            .collect()
    }
}

/// Every event queued so far.
fn drain(rx: &mut mpsc::Receiver<DiagnosisEvent>) -> Vec<DiagnosisEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

/// An event to fill a queue with; nothing reads it.
fn filler() -> DiagnosisEvent {
    DiagnosisEvent::Delivered {
        incident: IncidentRef {
            key: TargetKey::new(sample_target().id, "web-vitals", "uptime"),
            started_at: Utc::now(),
        },
        notifiers: Vec::new(),
        at: Utc::now(),
    }
}

/// The only alert `rig` sent, which must be a Down alert.
fn the_down_alert(rig: &Rig) -> AlertEvent {
    let sent = rig.notifier.sent();
    assert_eq!(
        sent.len(),
        1,
        "one Down alert from the third probe: {sent:?}"
    );
    let alert = sent.into_iter().next().unwrap();
    assert!(
        matches!(&alert.kind, AlertKind::StateChange(c) if c.to == HealthState::Down),
        "{alert:?}"
    );
    alert
}

#[tokio::test]
async fn a_stalled_diagnosis_host_changes_nothing_about_the_first_alert() {
    // A queue of one that nobody reads, already full: every offer drops.
    let (feed, _never_read) = DiagnosisFeed::channel(1);
    feed.offer(filler());
    assert_eq!(feed.dropped(), 0, "the filler fits");

    let stalled = Rig::uptime(vec![down()]);
    stalled.probe(3, Some(&feed)).await;
    let plain = Rig::uptime(vec![down()]);
    plain.probe(3, None).await;

    let with_host = the_down_alert(&stalled);
    let without = the_down_alert(&plain);
    assert_eq!(with_host.headline, without.headline);
    assert_eq!(with_host.target_name, without.target_name);
    assert_eq!(with_host.target_address, without.target_address);
    assert_eq!(with_host.plugin, without.plugin);
    assert_eq!(with_host.metric, without.metric);
    assert_eq!(with_host.samples, without.samples);
    assert_eq!(with_host.outage, without.outage);
    let (AlertKind::StateChange(a), AlertKind::StateChange(b)) = (&with_host.kind, &without.kind)
    else {
        unreachable!("both are state changes");
    };
    assert_eq!((a.from, a.to, &a.reason), (b.from, b.to, &b.reason));

    assert_eq!(
        feed.dropped(),
        2,
        "the third probe offers Opened and Delivered, and the full queue drops both"
    );
}

#[tokio::test]
async fn the_feed_is_offered_opened_then_delivered() {
    let (feed, mut rx) = DiagnosisFeed::channel(16);
    let rig = Rig::uptime(vec![down()]);

    rig.probe(3, Some(&feed)).await;

    let events = drain(&mut rx);
    assert_eq!(events.len(), 2, "Opened, then Delivered: {events:?}");
    let DiagnosisEvent::Opened {
        incident: opened,
        target,
        reason,
        opened_from_unknown,
        detected_at,
    } = &events[0]
    else {
        panic!("the first event is not Opened: {:?}", events[0]);
    };
    let DiagnosisEvent::Delivered {
        incident: delivered,
        notifiers,
        at,
    } = &events[1]
    else {
        panic!("the second event is not Delivered: {:?}", events[1]);
    };

    assert_eq!(opened, delivered, "both name the same incident");
    assert_eq!(opened.key, rig.key);
    assert_eq!(
        vec![opened.started_at],
        rig.recorded_downs(),
        "the incident starts at its recorded change to Down"
    );
    assert_eq!(target.id, rig.target.id);
    assert_eq!(
        reason.as_deref(),
        Some(DownReason::ConnectRefused.to_string().as_str())
    );
    assert!(*opened_from_unknown, "a key never probed before is Unknown");
    assert!(*detected_at >= opened.started_at);
    assert!(*at >= *detected_at);
    assert_eq!(notifiers, &vec![("recording".to_string(), None)]);
}

#[tokio::test]
async fn a_non_availability_down_offers_nothing() {
    let (feed, mut rx) = DiagnosisFeed::channel(16);
    let rig = Rig::tls(vec![down()]);

    rig.probe(3, Some(&feed)).await;

    the_down_alert(&rig);
    assert!(
        drain(&mut rx).is_empty(),
        "a TLS Down is not an availability outage"
    );
}

#[tokio::test]
async fn a_cooldown_deferred_down_is_still_offered_for_diagnosis() {
    let (feed, mut rx) = DiagnosisFeed::channel(16);
    let rig = Rig::uptime(vec![down()]);
    // Up, with an alert delivered a minute ago: inside the 15-minute
    // cooldown, so the next fresh Down alarm is deferred.
    let now = Utc::now();
    let up = TargetState {
        state: HealthState::Up,
        last_alert_at: Some(now - chrono::Duration::minutes(1)),
        last_alarm_attempt_at: Some(now - chrono::Duration::minutes(1)),
        ..TargetState::unknown(now - chrono::Duration::minutes(10))
    };
    rig.fake.save_state(&rig.key, &up).await.unwrap();

    rig.probe(3, Some(&feed)).await;

    assert!(
        rig.notifier.sent().is_empty(),
        "the cooldown defers the alarm: {:?}",
        rig.notifier.sent()
    );
    assert_eq!(rig.recorded_downs().len(), 1, "the Down is recorded");
    let events = drain(&mut rx);
    assert_eq!(
        events.len(),
        1,
        "Opened only; nothing was delivered: {events:?}"
    );
    let DiagnosisEvent::Opened {
        incident,
        opened_from_unknown,
        ..
    } = &events[0]
    else {
        panic!("not Opened: {:?}", events[0]);
    };
    assert_eq!(incident.key, rig.key);
    assert_eq!(vec![incident.started_at], rig.recorded_downs());
    assert!(!*opened_from_unknown, "it was Up before");
}

#[tokio::test]
async fn the_supervisor_hands_its_feed_to_every_target_task() {
    let factory: MetricFactory = Arc::new(|t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![down()]).availability());
        Ok(vec![(key, metric, Duration::from_millis(10))])
    });
    let (feed, mut rx) = DiagnosisFeed::channel(16);
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let supervisor = Supervisor::new(
        store,
        Vec::<Arc<dyn Notifier>>::new(),
        factory,
        CancellationToken::new(),
    )
    .with_diagnosis(feed);

    supervisor.apply(vec![sample_target()]).await;
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    supervisor.shutdown().await;

    let event = event
        .expect("no event reached the supervisor's feed")
        .expect("the feed closed");
    let DiagnosisEvent::Opened { incident, .. } = event else {
        panic!("not Opened: {event:?}");
    };
    assert_eq!(
        incident.key,
        TargetKey::new(sample_target().id, "web-vitals", "uptime")
    );
}
