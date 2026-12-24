//! The diagnosis host diagnoses each confirmed availability outage once and
//! sends its group one follow-up, only after the Down alert went out.
//!
//! Rationale (cause verifier, plan Task 10): the host is where the slice's
//! promises meet. A follow-up never arrives before its alert, goes once per
//! group whichever of verdict and delivery comes first, says nothing for
//! `unknown`, reaches only the notifiers that took the alert and opted in,
//! and no source or diagnoser can hang or crash a diagnosis into anything
//! but `unknown`. Each test drives the host with explicit `Opened` and
//! `Delivered` events over `FakeStore`, fake sources and recording
//! notifiers, so nothing here waits on a scheduler.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::cause::{CauseVerifier, CAUSE_VERIFIER_ID};
use beacon_core::diagnosis::{
    Cause, ChangeAction, ChangeEvent, EvidenceBundle, Fact, IncidentRef, Scope, ScopeItem, Verdict,
};
use beacon_core::diagnosis_host::{
    DiagnosisConfig, DiagnosisDeps, DiagnosisEvent, DiagnosisFeed, DiagnosisHost,
};
use beacon_core::domain::{
    DownReason, HealthState, RecordedChange, Target, TargetId, TargetKey, TargetState,
};
use beacon_core::evidence::{Diagnoser, EvidenceSources};
use beacon_core::notify::{AlertKind, FollowUp, Notifier, NotifierSet};
use beacon_core::store::{NewSilence, Store};
use beacon_core::testing::{
    sample_target, FakeChangeSource, FakeFactSource, FakeStore, HangingSource, RecordingNotifier,
};
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

const GUEST: &str = "proxmox:pve1/ct/101";

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// When the App02 incidents began, and when their Down was confirmed.
fn started() -> DateTime<Utc> {
    at("2026-11-03T09:00:00Z")
}

fn detected() -> DateTime<Utc> {
    at("2026-11-03T09:02:00Z")
}

/// A target behind the guest `pve1/ct/101`.
fn behind_guest(id: &str, name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(id.into());
    t.name = name.into();
    t.scope = Scope {
        items: vec![ScopeItem::parse_guest("pve1/ct/101").unwrap()],
    };
    t
}

fn app02() -> Target {
    behind_guest("app02", "App02")
}

fn incident(target: &Target, plugin: &str, metric: &str) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(target.id.clone(), plugin, metric),
        started_at: started(),
    }
}

/// Proxmox's view of the App02 guest: started two days ago, shut down by
/// root@pam half a minute before the incident began, not running now.
fn clean_stop_sources() -> EvidenceSources {
    let events = vec![
        ChangeEvent {
            at: at("2026-11-01T21:40:00Z"),
            source: "proxmox".into(),
            action: ChangeAction::Start,
            actor: Some("root@pam".into()),
            summary: "start of ct 105".into(),
            link: "UPID:pve:start".into(),
            scope: GUEST.into(),
        },
        ChangeEvent {
            at: at("2026-11-03T08:59:30Z"),
            source: "proxmox".into(),
            action: ChangeAction::Shutdown,
            actor: Some("root@pam".into()),
            summary: "shutdown of ct 105".into(),
            link: "UPID:pve:shutdown".into(),
            scope: GUEST.into(),
        },
    ];
    let facts = vec![Fact::Guest {
        scope: GUEST.into(),
        running: false,
        last_start: Some(at("2026-11-01T21:40:00Z")),
    }];
    EvidenceSources {
        changes: vec![Arc::new(FakeChangeSource::new("proxmox", events))],
        facts: vec![Arc::new(FakeFactSource::new("proxmox", facts))],
    }
}

fn availability(_plugin: &str, metric: &str) -> bool {
    matches!(metric, "uptime" | "ping" | "port")
}

struct Run {
    store: Arc<FakeStore>,
    notifiers: NotifierSet,
    host: DiagnosisHost,
    feed: DiagnosisFeed,
}

fn spawn(
    notifiers: Vec<Arc<dyn Notifier>>,
    sources: EvidenceSources,
    diagnosers: Vec<Arc<dyn Diagnoser>>,
    targets: Vec<Target>,
    config: DiagnosisConfig,
) -> Run {
    let store = Arc::new(FakeStore::new());
    let notifiers = NotifierSet::new(notifiers);
    let deps = DiagnosisDeps {
        store: store.clone() as Arc<dyn Store>,
        notifiers: notifiers.clone(),
        sources,
        diagnosers,
        targets: Arc::new(tokio::sync::RwLock::new(targets)),
        availability: Arc::new(availability),
    };
    let (host, feed) = DiagnosisHost::spawn(deps, config, &CancellationToken::new());
    Run {
        store,
        notifiers,
        host,
        feed,
    }
}

fn verifier() -> Vec<Arc<dyn Diagnoser>> {
    vec![Arc::new(CauseVerifier::default())]
}

fn opened(target: &Target, incident: &IncidentRef) -> DiagnosisEvent {
    DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: target.clone(),
        reason: Some("connection refused".into()),
        opened_from_unknown: false,
        detected_at: detected(),
    }
}

fn delivered(incident: &IncidentRef, to: &[(&str, Option<&str>)]) -> DiagnosisEvent {
    DiagnosisEvent::Delivered {
        incident: incident.clone(),
        notifiers: to
            .iter()
            .map(|(name, host)| (name.to_string(), host.map(str::to_string)))
            .collect(),
        at: detected(),
    }
}

const RECORDING: (&str, Option<&str>) = ("recording", None);

/// Save `state` for `key`, as the scheduler has by the time it offers.
async fn set_state(store: &FakeStore, key: &TargetKey, state: HealthState) {
    let mut s = TargetState::unknown(started());
    s.state = state;
    s.since = started();
    store.save_state(key, &s).await.unwrap();
}

/// Poll `check` every 10 ms for up to 3 s; true once it holds.
async fn eventually<F, Fut>(mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

async fn finished(store: &FakeStore, incident: &IncidentRef) -> bool {
    store
        .diagnosis(incident, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .is_some_and(|row| !row.pending && row.group.is_some())
}

async fn verdict(store: &FakeStore, incident: &IncidentRef) -> Verdict {
    store
        .diagnosis(incident, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .expect("a diagnosis row")
        .verdict
        .expect("a verdict")
}

async fn group_sent(store: &FakeStore, incident: &IncidentRef) -> bool {
    let Some(row) = store.diagnosis(incident, CAUSE_VERIFIER_ID).await.unwrap() else {
        return false;
    };
    let Some(id) = row.group else {
        return false;
    };
    store
        .group(id)
        .await
        .unwrap()
        .is_some_and(|g| g.followup_sent_at.is_some())
}

fn follow_ups(notifier: &RecordingNotifier) -> Vec<FollowUp> {
    notifier
        .sent()
        .into_iter()
        .filter_map(|e| match e.kind {
            AlertKind::FollowUp(f) => Some(f),
            _ => None,
        })
        .collect()
}

/// Long enough for a second, wrong follow-up to have gone if one would.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Waits for a gate before giving the cause verifier's own verdict, so a
/// test can hold the verdict back until a delivery is in.
struct GatedVerifier {
    gate: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Diagnoser for GatedVerifier {
    fn id(&self) -> &str {
        CAUSE_VERIFIER_ID
    }

    async fn diagnose(&self, bundle: &EvidenceBundle) -> Verdict {
        self.gate.notified().await;
        CauseVerifier::default().diagnose(bundle).await
    }
}

struct PanickingDiagnoser;

#[async_trait]
impl Diagnoser for PanickingDiagnoser {
    fn id(&self) -> &str {
        CAUSE_VERIFIER_ID
    }

    async fn diagnose(&self, _bundle: &EvidenceBundle) -> Verdict {
        panic!("a diagnoser bug");
    }
}

#[tokio::test]
async fn a_clean_stop_follows_up_once_after_its_alert() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));

    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let f = &sent[0];
    assert_eq!(f.cause, Cause::CleanStop, "{:?}", f.evidence);
    assert!(f.ask, "a clean stop asks whether it was planned");
    assert_eq!(f.incidents, vec![inc.clone()]);
    assert_eq!(f.actor.as_deref(), Some("root@pam"));
    assert_eq!(f.stopped_at, Some(at("2026-11-03T08:59:30Z")));
    assert!(!f.recovered, "the target is still down");
    let event = &phone.sent()[0];
    assert_eq!(event.target_name, "App02");
    assert_eq!(event.incident.as_ref(), Some(&inc));
    assert!(
        event.headline.contains("stopped cleanly") && event.headline.contains("root@pam"),
        "{}",
        event.headline
    );
    assert!(group_sent(&run.store, &inc).await);
    run.host.stop().await;
}

/// Proxmox's view of a guest BEACON meets already off: started twelve days
/// before the incident, shut down by root@pam nine days before it, not
/// running now. Both tasks are older than the host's 7-day lookback.
fn long_stopped_sources() -> EvidenceSources {
    let events = vec![
        ChangeEvent {
            at: at("2026-10-22T21:40:00Z"),
            source: "proxmox".into(),
            action: ChangeAction::Start,
            actor: Some("root@pam".into()),
            summary: "start of ct 105".into(),
            link: "UPID:pve:start-old".into(),
            scope: GUEST.into(),
        },
        ChangeEvent {
            at: at("2026-10-25T23:16:00Z"),
            source: "proxmox".into(),
            action: ChangeAction::Shutdown,
            actor: Some("root@pam".into()),
            summary: "shutdown of ct 105".into(),
            link: "UPID:pve:shutdown-old".into(),
            scope: GUEST.into(),
        },
    ];
    let facts = vec![Fact::Guest {
        scope: GUEST.into(),
        running: false,
        last_start: Some(at("2026-10-22T21:40:00Z")),
    }];
    EvidenceSources {
        changes: vec![Arc::new(FakeChangeSource::new("proxmox", events))],
        facts: vec![Arc::new(FakeFactSource::new("proxmox", facts))],
    }
}

/// Spec, Proxmox: the task history is read "back to its most recent start
/// task, not a fixed window", so a Down BEACON never saw begin (the proof
/// instance meeting the App02 still shut down, merge bar 2) comes out
/// `clean_stop`. Found live on 2026-11-10: the source returned the
/// shutdown, the store kept it, and the host then read the store only
/// back to its lookback, so the verifier saw no request and said `crash`.
#[tokio::test]
async fn a_down_beacon_never_saw_begin_reads_back_to_the_last_start() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        long_stopped_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(DiagnosisEvent::Opened {
        incident: inc.clone(),
        target: target.clone(),
        reason: Some("response timed out".into()),
        opened_from_unknown: true,
        detected_at: detected(),
    });
    run.feed.offer(delivered(&inc, &[RECORDING]));

    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let f = &sent[0];
    assert_eq!(f.cause, Cause::CleanStop, "{:?}", f.evidence);
    assert_eq!(f.actor.as_deref(), Some("root@pam"));
    assert_eq!(f.stopped_at, Some(at("2026-10-25T23:16:00Z")));
    run.host.stop().await;
}

#[tokio::test]
async fn delivered_before_the_verdict_still_follows_up_once() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let gate = Arc::new(tokio::sync::Notify::new());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        vec![Arc::new(GatedVerifier { gate: gate.clone() })],
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async {
            run.store
                .diagnosis(&inc, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|row| row.pending && !row.delivered_to.is_empty())
        })
        .await,
        "the delivery was never noted on the pending diagnosis"
    );
    assert!(follow_ups(&phone).is_empty(), "no verdict yet");

    gate.notify_one();
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up once the verdict came in"
    );
    settle().await;
    assert_eq!(follow_ups(&phone).len(), 1);
    run.host.stop().await;
}

#[tokio::test]
async fn a_verdict_before_delivery_waits_for_the_alert() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| finished(&run.store, &inc)).await,
        "the diagnosis never finished"
    );
    settle().await;
    assert!(
        follow_ups(&phone).is_empty(),
        "a follow-up went before its alert"
    );

    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up after the alert was delivered"
    );
    settle().await;
    assert_eq!(follow_ups(&phone).len(), 1);
    run.host.stop().await;
}

#[tokio::test]
async fn unknown_sends_no_follow_up() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    // No source: nothing can be learnt about the guest.
    let run = spawn(
        vec![phone.clone()],
        EvidenceSources::default(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| finished(&run.store, &inc)).await,
        "the diagnosis never finished"
    );
    assert_eq!(verdict(&run.store, &inc).await.cause, Cause::Unknown);
    settle().await;
    assert!(follow_ups(&phone).is_empty(), "{:?}", follow_ups(&phone));
    run.host.stop().await;
}

#[tokio::test]
async fn hanging_sources_give_unknown_within_the_deadline() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let config = DiagnosisConfig {
        deadline: Duration::from_millis(200),
        ..DiagnosisConfig::default()
    };
    let run = spawn(
        vec![phone.clone()],
        EvidenceSources {
            changes: vec![Arc::new(HangingSource)],
            facts: vec![Arc::new(HangingSource)],
        },
        verifier(),
        vec![target.clone()],
        config,
    );
    let inc = incident(&target, "web-vitals", "uptime");

    let began = Instant::now();
    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| async {
            run.store
                .diagnosis(&inc, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|row| !row.pending)
        })
        .await,
        "the diagnosis never finished"
    );
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "took {:?}",
        began.elapsed()
    );
    let v = verdict(&run.store, &inc).await;
    assert_eq!(v.cause, Cause::Unknown, "{:?}", v.evidence);
    assert!(
        v.evidence
            .iter()
            .any(|l| l.contains("hanging") && l.contains("no answer within")),
        "{:?}",
        v.evidence
    );
    run.host.stop().await;
}

#[tokio::test]
async fn a_panicking_diagnoser_gives_unknown() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        vec![Arc::new(PanickingDiagnoser)],
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async {
            run.store
                .diagnosis(&inc, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|row| !row.pending)
        })
        .await,
        "the diagnosis never finished"
    );
    assert_eq!(verdict(&run.store, &inc).await.cause, Cause::Unknown);
    settle().await;
    assert!(follow_ups(&phone).is_empty());
    run.host.stop().await;
}

#[tokio::test]
async fn one_shutdown_behind_ping_port_and_uptime_sends_one_follow_up() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let host_target = behind_guest("app02-host", "App02 host");
    let web = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![host_target.clone(), web.clone()],
        DiagnosisConfig::default(),
    );
    let ping = incident(&host_target, "network", "ping");
    let port = incident(&host_target, "network", "port");
    let uptime = incident(&web, "web-vitals", "uptime");
    for inc in [&ping, &port, &uptime] {
        set_state(&run.store, &inc.key, HealthState::Down).await;
    }

    run.feed.offer(opened(&host_target, &ping));
    run.feed.offer(opened(&host_target, &port));
    run.feed.offer(opened(&web, &uptime));
    assert!(
        eventually(|| async {
            finished(&run.store, &ping).await
                && finished(&run.store, &port).await
                && finished(&run.store, &uptime).await
        })
        .await,
        "the three diagnoses never finished"
    );
    for inc in [&ping, &port, &uptime] {
        run.feed.offer(delivered(inc, &[RECORDING]));
    }

    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "one stop, one question: {sent:?}");
    let mut got = sent[0].incidents.clone();
    got.sort_by(|a, b| a.key.cmp(&b.key));
    let mut want = vec![ping, port, uptime];
    want.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(got, want);
    run.host.stop().await;
}

#[tokio::test]
async fn a_notifier_whose_alert_failed_gets_no_follow_up() {
    let took_it = Arc::new(RecordingNotifier::with_follow_ups().at_host("a.example"));
    let failed = Arc::new(RecordingNotifier::with_follow_ups().at_host("b.example"));
    let target = app02();
    let run = spawn(
        vec![took_it.clone(), failed.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    // Only the first notifier accepted the Down alert.
    run.feed
        .offer(delivered(&inc, &[("recording", Some("a.example"))]));

    assert!(
        eventually(|| async { !follow_ups(&took_it).is_empty() }).await,
        "the notifier that took the alert got no follow-up"
    );
    settle().await;
    assert_eq!(follow_ups(&took_it).len(), 1);
    assert!(
        follow_ups(&failed).is_empty(),
        "a follow-up reached a notifier that never got its alert"
    );
    run.host.stop().await;
}

#[tokio::test]
async fn a_target_recovered_before_the_follow_up_says_so() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    // Back up by the time the follow-up is ready.
    set_state(&run.store, &inc.key, HealthState::Up).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    let f = &follow_ups(&phone)[0];
    assert!(f.recovered, "{f:?}");
    assert!(
        phone.sent()[0].headline.contains("It has since recovered."),
        "{}",
        phone.sent()[0].headline
    );
    run.host.stop().await;
}

#[tokio::test]
async fn follow_ups_off_sends_nothing_but_marks_the_group() {
    // Follow-ups are off by default.
    let phone = Arc::new(RecordingNotifier::new());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| group_sent(&run.store, &inc)).await,
        "the group was never marked sent"
    );
    assert_eq!(verdict(&run.store, &inc).await.cause, Cause::CleanStop);
    settle().await;
    assert!(phone.sent().is_empty(), "{:?}", phone.sent());
    // The set is still the one the host was given.
    assert_eq!(run.notifiers.snapshot().len(), 1);
    run.host.stop().await;
}

/// Run a clean stop to a finished verdict, then let `break_store` break a
/// store read before the alert is delivered, so the read fails only after
/// the follow-up's group has been marked sent.
async fn follow_up_after(break_store: impl FnOnce(&FakeStore)) -> (Run, Arc<RecordingNotifier>) {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| finished(&run.store, &inc)).await,
        "the diagnosis never finished"
    );
    break_store(&run.store);
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| group_sent(&run.store, &inc)).await,
        "the group was never marked sent"
    );
    settle().await;
    (run, phone)
}

#[tokio::test]
async fn a_follow_up_still_goes_when_its_group_members_cannot_be_read() {
    // Once the group is marked sent no later call can send it, so a failed
    // read after that point must degrade, not lose the follow-up for good.
    let (run, phone) = follow_up_after(FakeStore::fail_group_members).await;
    let inc = incident(&app02(), "web-vitals", "uptime");
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "the follow-up was lost: {sent:?}");
    assert_eq!(sent[0].incidents, vec![inc]);
    assert_eq!(sent[0].cause, Cause::CleanStop);
    run.host.stop().await;
}

#[tokio::test]
async fn a_follow_up_still_goes_when_its_actor_cannot_be_read() {
    let (run, phone) = follow_up_after(FakeStore::fail_change_events_in).await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "the follow-up was lost: {sent:?}");
    assert_eq!(sent[0].cause, Cause::CleanStop);
    assert_eq!(sent[0].actor, None, "no actor could be read");
    assert_eq!(sent[0].stopped_at, None);
    run.host.stop().await;
}

#[tokio::test]
async fn a_clean_stop_inside_a_target_silence_follows_up_as_planned() {
    // Host step 5: the target's own silences reach the verifier, so a stop
    // made while the target was silenced is planned, and nobody is asked.
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;
    // Silenced from 08:30 to 10:00; the shutdown came at 08:59:30.
    run.store
        .add_silence(&NewSilence {
            target: Some(target.id.clone()),
            starts_at: at("2026-11-03T08:30:00Z"),
            ends_at: at("2026-11-03T10:00:00Z"),
            reason: Some("patching".into()),
            created_at: at("2026-11-03T08:29:00Z"),
        })
        .await
        .unwrap();

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let f = &sent[0];
    assert_eq!(f.cause, Cause::Planned, "{:?}", f.evidence);
    assert!(!f.ask, "a planned stop asks nothing");
    assert_eq!(f.planned_until, Some(at("2026-11-03T10:00:00Z")));
    run.host.stop().await;
}

/// Seen in the proof (P4, 2026-11-10): the silence was ended early, and the
/// follow-up still said "the silence ended at 17:14", its scheduled end.
/// The follow-up is built when the held alert goes out, so it names the
/// silence's end as it stands then.
#[tokio::test]
async fn a_planned_follow_up_names_the_silences_actual_end() {
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;
    let silence = run
        .store
        .add_silence(&NewSilence {
            target: Some(target.id.clone()),
            starts_at: at("2026-11-03T08:30:00Z"),
            ends_at: at("2026-11-03T10:00:00Z"),
            reason: Some("patching".into()),
            created_at: at("2026-11-03T08:29:00Z"),
        })
        .await
        .unwrap();

    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| finished(&run.store, &inc)).await,
        "the diagnosis did not finish"
    );
    // Ended by hand at 09:05, before the held alert goes out.
    run.store
        .end_silence(silence.id, at("2026-11-03T09:05:00Z"))
        .await
        .unwrap();
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let f = &follow_ups(&phone)[0];
    assert_eq!(f.cause, Cause::Planned, "{:?}", f.evidence);
    assert_eq!(f.planned_until, Some(at("2026-11-03T09:05:00Z")));
    run.host.stop().await;
}

/// Record a change of `key` from Up to Down at `when`.
async fn record_down(store: &FakeStore, key: &TargetKey, when: &str) {
    store
        .record_change(
            key,
            &RecordedChange::State {
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(DownReason::ConnectRefused),
                at: at(when),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn also_down_names_only_other_targets_down_on_availability() {
    // Host step 4: co-failures come from the stored state changes, keeping
    // only availability metrics on other targets, each folded into its
    // incident.
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let mut ha = sample_target();
    ha.id = TargetId("ha".into());
    ha.name = "home-automation".into();
    let mut nas = sample_target();
    nas.id = TargetId("nas".into());
    nas.name = "NAS".into();
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone(), ha.clone(), nas.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;
    // All inside the co-failure window around 09:00:00.
    let ha_ping = TargetKey::new(ha.id.clone(), "network", "ping");
    let nas_ttfb = TargetKey::new(nas.id.clone(), "web-vitals", "ttfb");
    let app02_ping = TargetKey::new(target.id.clone(), "network", "ping");
    record_down(&run.store, &ha_ping, "2026-11-03T09:00:30Z").await;
    // Not an availability metric.
    record_down(&run.store, &nas_ttfb, "2026-11-03T09:00:20Z").await;
    // The target's own other metric.
    record_down(&run.store, &app02_ping, "2026-11-03T09:00:10Z").await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));
    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "no follow-up was sent"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].cause, Cause::CleanStop, "{:?}", sent[0].evidence);
    assert_eq!(sent[0].also_down, vec!["home-automation".to_string()]);
    run.host.stop().await;
}

/// An unscoped target: every incident of it is `unknown` on its own.
fn unscoped(id: &str, name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(id.into());
    t.name = name.into();
    t
}

/// `target`'s `plugin/metric` incident that began at `when`.
fn incident_at(target: &Target, plugin: &str, metric: &str, when: &str) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(target.id.clone(), plugin, metric),
        started_at: at(when),
    }
}

/// Record `incident`'s Down and diagnose it as the scheduler would: the
/// change, the state, `Opened` and its alert's delivery.
async fn go_down(run: &Run, target: &Target, incident: &IncidentRef) {
    record_down(&run.store, &incident.key, &incident.started_at.to_rfc3339()).await;
    set_state(&run.store, &incident.key, HealthState::Down).await;
    run.feed.offer(opened(target, incident));
    run.feed.offer(delivered(incident, &[RECORDING]));
}

/// The follow-ups that name `incident` among their incidents.
fn follow_ups_for(notifier: &RecordingNotifier, incident: &IncidentRef) -> Vec<FollowUp> {
    follow_ups(notifier)
        .into_iter()
        .filter(|f| f.incidents.contains(incident))
        .collect()
}

#[tokio::test]
async fn a_shared_outage_with_no_cause_of_its_own_still_follows_up() {
    // The spec's `shared` is assigned whatever the per-target evidence
    // says, and its follow-up lists the others: two unscoped targets down
    // together are each `unknown` on their own, and the follow-up still
    // goes, saying what else is down.
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let ha = unscoped("ha", "home-automation");
    let agent = unscoped("agent", "automation-agent");
    let run = spawn(
        vec![phone.clone()],
        EvidenceSources::default(),
        verifier(),
        vec![ha.clone(), agent.clone()],
        DiagnosisConfig::default(),
    );
    // home-automation's Down is recorded; its own diagnosis is not run.
    let ha_ping = TargetKey::new(ha.id.clone(), "network", "ping");
    record_down(&run.store, &ha_ping, "2026-11-03T09:00:00Z").await;
    let inc = incident_at(&agent, "web-vitals", "uptime", "2026-11-03T09:00:30Z");
    go_down(&run, &agent, &inc).await;

    assert!(
        eventually(|| async { !follow_ups(&phone).is_empty() }).await,
        "a shared outage sent no follow-up"
    );
    settle().await;
    let sent = follow_ups(&phone);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].cause, Cause::Unknown, "{:?}", sent[0].evidence);
    assert_eq!(sent[0].also_down, vec!["home-automation".to_string()]);
    run.host.stop().await;
}

#[tokio::test]
async fn the_first_of_two_shared_targets_learns_of_the_second() {
    // home-automation is confirmed and diagnosed before the automation-agent's
    // Down is recorded, so it sees no co-failure then. When the House
    // agent is diagnosed, home-automation's stored verdict gains it (a later
    // update), and as home-automation has had no follow-up yet, each target
    // gets one naming the other.
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let ha = unscoped("ha", "home-automation");
    let agent = unscoped("agent", "automation-agent");
    let run = spawn(
        vec![phone.clone()],
        EvidenceSources::default(),
        verifier(),
        vec![ha.clone(), agent.clone()],
        DiagnosisConfig::default(),
    );
    let ha_inc = incident_at(&ha, "network", "ping", "2026-11-03T09:00:00Z");
    go_down(&run, &ha, &ha_inc).await;
    assert!(
        eventually(|| finished(&run.store, &ha_inc)).await,
        "home-automation's diagnosis never finished"
    );
    assert!(verdict(&run.store, &ha_inc).await.shared_with.is_empty());

    let agent_inc = incident_at(&agent, "web-vitals", "uptime", "2026-11-03T09:00:30Z");
    go_down(&run, &agent, &agent_inc).await;

    assert!(
        eventually(|| async {
            verdict(&run.store, &ha_inc)
                .await
                .shared_with
                .iter()
                .any(|c| c.target == agent.id)
        })
        .await,
        "home-automation's verdict never learnt the automation-agent went down with it: {:?}",
        verdict(&run.store, &ha_inc).await
    );
    assert!(
        eventually(|| async {
            !follow_ups_for(&phone, &ha_inc).is_empty()
                && !follow_ups_for(&phone, &agent_inc).is_empty()
        })
        .await,
        "not both followed up: {:?}",
        follow_ups(&phone)
    );
    settle().await;
    let for_ha = follow_ups_for(&phone, &ha_inc);
    let for_agent = follow_ups_for(&phone, &agent_inc);
    assert_eq!(for_ha.len(), 1, "{for_ha:?}");
    assert_eq!(for_agent.len(), 1, "{for_agent:?}");
    assert_eq!(for_ha[0].also_down, vec!["automation-agent".to_string()]);
    assert_eq!(for_agent[0].also_down, vec!["home-automation".to_string()]);
    run.host.stop().await;
}

#[tokio::test]
async fn a_follow_up_already_sent_is_not_sent_again_when_a_co_failure_joins() {
    // The App02's clean stop is followed up before the automation-agent goes
    // down. The automation-agent's diagnosis adds itself to the App02's stored
    // verdict, so the incident shows it, but the App02's group has had its
    // one follow-up and gets no second.
    let phone = Arc::new(RecordingNotifier::with_follow_ups());
    let target = app02();
    let agent = unscoped("agent", "automation-agent");
    let run = spawn(
        vec![phone.clone()],
        clean_stop_sources(),
        verifier(),
        vec![target.clone(), agent.clone()],
        DiagnosisConfig::default(),
    );
    let app02_inc = incident(&target, "web-vitals", "uptime");
    go_down(&run, &target, &app02_inc).await;
    assert!(
        eventually(|| async { !follow_ups_for(&phone, &app02_inc).is_empty() }).await,
        "the clean stop was not followed up"
    );
    assert!(follow_ups_for(&phone, &app02_inc)[0].also_down.is_empty());

    let agent_inc = incident_at(&agent, "web-vitals", "uptime", "2026-11-03T09:00:40Z");
    go_down(&run, &agent, &agent_inc).await;
    assert!(
        eventually(|| async {
            verdict(&run.store, &app02_inc)
                .await
                .shared_with
                .iter()
                .any(|c| c.target == agent.id)
        })
        .await,
        "the App02's verdict never learnt the automation-agent went down with it: {:?}",
        verdict(&run.store, &app02_inc).await
    );
    let app02_verdict = verdict(&run.store, &app02_inc).await;
    assert_eq!(
        app02_verdict.cause,
        Cause::CleanStop,
        "the cause is kept beside it"
    );
    assert!(
        eventually(|| async { !follow_ups_for(&phone, &agent_inc).is_empty() }).await,
        "the automation-agent was not followed up"
    );
    settle().await;
    assert_eq!(
        follow_ups_for(&phone, &app02_inc).len(),
        1,
        "{:?}",
        follow_ups(&phone)
    );
    assert_eq!(
        follow_ups_for(&phone, &agent_inc)[0].also_down,
        vec!["App02".to_string()]
    );
    run.host.stop().await;
}

/// Keeps every bundle it is given and concludes nothing, standing in for
/// slice 19's AI diagnoser beside the cause verifier.
struct RecordingDiagnoser {
    seen: Arc<std::sync::Mutex<Vec<EvidenceBundle>>>,
}

#[async_trait]
impl Diagnoser for RecordingDiagnoser {
    fn id(&self) -> &str {
        "recording"
    }

    async fn diagnose(&self, bundle: &EvidenceBundle) -> Verdict {
        self.seen.lock().unwrap().push(bundle.clone());
        Verdict {
            cause: Cause::Unknown,
            evidence: Vec::new(),
            explained_by: None,
            shared_with: Vec::new(),
            planned_until: None,
        }
    }
}

#[tokio::test]
async fn a_later_diagnoser_is_given_the_cause_verifiers_verdict() {
    // The spec: the seam must let slice 19 register an AI diagnoser beside
    // the cause verifier "that is given the verifier's verdict as part of
    // what it reads". Diagnosers run in order, and each is given the
    // verdicts of those before it.
    let target = app02();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let diagnosers: Vec<Arc<dyn Diagnoser>> = vec![
        Arc::new(CauseVerifier::default()),
        Arc::new(RecordingDiagnoser { seen: seen.clone() }),
    ];
    let run = spawn(
        Vec::new(),
        clean_stop_sources(),
        diagnosers,
        vec![target.clone()],
        DiagnosisConfig::default(),
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;
    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| async { !seen.lock().unwrap().is_empty() }).await,
        "the second diagnoser never ran"
    );
    let bundle = seen.lock().unwrap()[0].clone();
    assert_eq!(bundle.verdicts.len(), 1, "{:?}", bundle.verdicts);
    let (id, given) = &bundle.verdicts[0];
    assert_eq!(id, CAUSE_VERIFIER_ID);
    assert_eq!(given.cause, Cause::CleanStop, "{:?}", given.evidence);
    assert_eq!(
        *given,
        verdict(&run.store, &inc).await,
        "the verdict as stored"
    );
    run.host.stop().await;
}

/// Returns a sequence of fact responses on consecutive calls (holding the last
/// response once the sequence is exhausted), simulating `beacon-docker-facts`
/// writing fresher facts after the timer ticks.
struct SequencedFactSource {
    responses: std::sync::Mutex<std::collections::VecDeque<Vec<Fact>>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl SequencedFactSource {
    fn new(responses: Vec<Vec<Fact>>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl beacon_core::evidence::FactSource for SequencedFactSource {
    fn id(&self) -> &str {
        "host"
    }

    fn covers(&self, item: &ScopeItem) -> bool {
        matches!(item, ScopeItem::Container { .. })
    }

    async fn facts(
        &self,
        _scope: &ScopeItem,
        _ctx: &beacon_core::evidence::SourceContext<'_>,
    ) -> Result<Vec<Fact>, beacon_core::evidence::SourceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut queue = self.responses.lock().unwrap();
        if queue.len() > 1 {
            Ok(queue.pop_front().unwrap())
        } else {
            Ok(queue.front().cloned().unwrap_or_default())
        }
    }
}

fn behind_container(id: &str, name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(id.into());
    t.name = name.into();
    t.scope = Scope {
        items: vec![ScopeItem::Container {
            exporter: TargetId("vm-901".into()),
            name: "demo-app".into(),
        }],
    };
    t
}

#[tokio::test]
async fn stale_docker_facts_trigger_one_delayed_recheck_and_send_one_followup() {
    let ctr_scope = "docker:vm-901/demo-app";
    let target = behind_container("demo-app", "demo-app");

    // First read: facts written 20 s before `started()` (still showing running).
    let stale_facts = vec![Fact::Container {
        scope: ctr_scope.into(),
        running: true,
        started_at: Some(at("2026-11-03T08:00:00Z")),
        finished_at: None,
        exit_code: None,
        oom_killed: false,
        written_at: at("2026-11-03T08:59:40Z"),
    }];
    // Second read (after the delayed re-check): fresh facts written after
    // `started()`, showing the container exited cleanly right before `started()`.
    let fresh_facts = vec![Fact::Container {
        scope: ctr_scope.into(),
        running: false,
        started_at: Some(at("2026-11-03T08:00:00Z")),
        finished_at: Some(at("2026-11-03T08:59:58Z")),
        exit_code: Some(0),
        oom_killed: false,
        written_at: at("2026-11-03T09:00:12Z"),
    }];
    let fact_source = Arc::new(SequencedFactSource::new(vec![stale_facts, fresh_facts]));
    let stop_event = ChangeEvent {
        at: at("2026-11-03T08:59:55Z"),
        source: "docker".into(),
        action: ChangeAction::Stop,
        actor: None,
        summary: "stop of demo-app".into(),
        link: "docker:stop:1".into(),
        scope: ctr_scope.into(),
    };
    let sources = EvidenceSources {
        changes: vec![Arc::new(FakeChangeSource::new("host", vec![stop_event]))],
        facts: vec![fact_source.clone()],
    };
    let notifier = Arc::new(RecordingNotifier::with_follow_ups());
    let config = DiagnosisConfig {
        stale_docker_retry: Some(Duration::from_millis(80)),
        ..DiagnosisConfig::default()
    };
    let run = spawn(
        vec![notifier.clone()],
        sources,
        verifier(),
        vec![target.clone()],
        config,
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    run.feed.offer(delivered(&inc, &[RECORDING]));

    assert!(
        eventually(|| async { finished(&run.store, &inc).await }).await,
        "diagnosis never finished after delayed re-check"
    );
    assert_eq!(fact_source.calls(), 2, "expected initial read + one retry");
    let v = verdict(&run.store, &inc).await;
    assert_eq!(v.cause, Cause::CleanStop, "{:?}", v.evidence);

    assert!(
        eventually(|| async { !follow_ups(&notifier).is_empty() }).await,
        "expected one follow-up after delayed re-check"
    );
    settle().await;
    let sent = follow_ups(&notifier);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].cause, Cause::CleanStop);
    run.host.stop().await;
}

#[tokio::test]
async fn persistently_stale_docker_facts_settle_as_unknown_after_one_recheck() {
    let ctr_scope = "docker:vm-901/demo-app";
    let target = behind_container("demo-app", "demo-app");

    let stale_facts = vec![Fact::Container {
        scope: ctr_scope.into(),
        running: true,
        started_at: Some(at("2026-11-03T08:00:00Z")),
        finished_at: None,
        exit_code: None,
        oom_killed: false,
        written_at: at("2026-11-03T08:59:40Z"),
    }];
    let fact_source = Arc::new(SequencedFactSource::new(vec![stale_facts]));
    let sources = EvidenceSources {
        changes: vec![],
        facts: vec![fact_source.clone()],
    };
    let config = DiagnosisConfig {
        stale_docker_retry: Some(Duration::from_millis(50)),
        ..DiagnosisConfig::default()
    };
    let run = spawn(
        Vec::new(),
        sources,
        verifier(),
        vec![target.clone()],
        config,
    );
    let inc = incident(&target, "web-vitals", "uptime");
    set_state(&run.store, &inc.key, HealthState::Down).await;

    run.feed.offer(opened(&target, &inc));
    assert!(
        eventually(|| async { finished(&run.store, &inc).await }).await,
        "diagnosis never settled as unknown"
    );
    assert_eq!(
        fact_source.calls(),
        2,
        "expected initial read + exactly one bounded retry"
    );
    let v = verdict(&run.store, &inc).await;
    assert_eq!(v.cause, Cause::Unknown, "{:?}", v.evidence);
    run.host.stop().await;
}
