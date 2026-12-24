//! A restart leaves no diagnosis pending and sends no follow-up twice, and
//! a notifier reload between the alert and the follow-up is honoured.
//!
//! Rationale (cause verifier, plan Task 10; review focus 3 and 5): the host
//! runs in a process that is restarted for every deploy and has its
//! notifiers swapped on every settings save. A diagnosis cut off by a
//! restart must not stay pending for ever, a group already followed up
//! must stay followed up across the restart, and a follow-up must go only
//! to notifiers that are still configured, took the incident's alert and
//! still have follow-ups on, even when the set changed while the verdict
//! was being worked out.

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
use beacon_core::domain::{HealthState, Target, TargetId, TargetKey, TargetState};
use beacon_core::evidence::{Diagnoser, EvidenceSources};
use beacon_core::notify::{AlertKind, Notifier, NotifierSet};
use beacon_core::store::{GroupChoice, Store};
use beacon_core::testing::{
    sample_target, FakeChangeSource, FakeFactSource, FakeStore, RecordingNotifier,
};
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

const GUEST: &str = "proxmox:pve1/ct/101";

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn started() -> DateTime<Utc> {
    at("2026-11-03T09:00:00Z")
}

fn detected() -> DateTime<Utc> {
    at("2026-11-03T09:02:00Z")
}

fn app02() -> Target {
    let mut t = sample_target();
    t.id = TargetId("app02".into());
    t.name = "App02".into();
    t.scope = Scope {
        items: vec![ScopeItem::parse_guest("pve1/ct/101").unwrap()],
    };
    t
}

fn incident(metric: &str) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(TargetId("app02".into()), "network", metric),
        started_at: started(),
    }
}

fn shutdown_events() -> Vec<ChangeEvent> {
    vec![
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
    ]
}

fn clean_stop_sources() -> EvidenceSources {
    let facts = vec![Fact::Guest {
        scope: GUEST.into(),
        running: false,
        last_start: Some(at("2026-11-01T21:40:00Z")),
    }];
    EvidenceSources {
        changes: vec![Arc::new(FakeChangeSource::new(
            "proxmox",
            shutdown_events(),
        ))],
        facts: vec![Arc::new(FakeFactSource::new("proxmox", facts))],
    }
}

fn availability(_plugin: &str, metric: &str) -> bool {
    matches!(metric, "uptime" | "ping" | "port")
}

fn spawn(
    store: Arc<FakeStore>,
    notifiers: NotifierSet,
    diagnosers: Vec<Arc<dyn Diagnoser>>,
) -> (DiagnosisHost, DiagnosisFeed) {
    let deps = DiagnosisDeps {
        store: store as Arc<dyn Store>,
        notifiers,
        sources: clean_stop_sources(),
        diagnosers,
        targets: Arc::new(tokio::sync::RwLock::new(vec![app02()])),
        availability: Arc::new(availability),
    };
    DiagnosisHost::spawn(deps, DiagnosisConfig::default(), &CancellationToken::new())
}

fn opened(incident: &IncidentRef) -> DiagnosisEvent {
    DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: app02(),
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

async fn set_down(store: &FakeStore, key: &TargetKey) {
    let mut s = TargetState::unknown(started());
    s.state = HealthState::Down;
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

fn follow_up_count(notifier: &RecordingNotifier) -> usize {
    notifier
        .sent()
        .iter()
        .filter(|e| matches!(e.kind, AlertKind::FollowUp(_)))
        .count()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Waits for a gate before giving the cause verifier's own verdict.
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

#[tokio::test]
async fn a_restart_leaves_no_pending_diagnosis_and_no_second_follow_up() {
    let store = Arc::new(FakeStore::new());
    let phone = Arc::new(RecordingNotifier::with_follow_ups());

    // What the last process left behind. The ping incident was being
    // diagnosed when it stopped.
    let interrupted = incident("ping");
    assert!(store
        .open_diagnosis(&interrupted, CAUSE_VERIFIER_ID, detected())
        .await
        .unwrap());
    // The port incident was diagnosed, delivered and followed up.
    let followed_up = incident("port");
    set_down(&store, &followed_up.key).await;
    store
        .record_change_events(&shutdown_events())
        .await
        .unwrap();
    let shutdown = store
        .change_events_in(
            &[GUEST.to_string()],
            started() - chrono::Duration::days(7),
            detected(),
        )
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.event.action == ChangeAction::Shutdown)
        .expect("the shutdown is stored");
    assert!(store
        .open_diagnosis(&followed_up, CAUSE_VERIFIER_ID, detected())
        .await
        .unwrap());
    store
        .finish_diagnosis(
            &followed_up,
            CAUSE_VERIFIER_ID,
            &Verdict {
                cause: Cause::CleanStop,
                evidence: vec!["proxmox: shutdown of ct/105 requested".into()],
                explained_by: Some(shutdown.id),
                shared_with: Vec::new(),
                planned_until: None,
            },
        )
        .await
        .unwrap();
    store
        .note_delivered(
            &followed_up,
            CAUSE_VERIFIER_ID,
            &[("recording".to_string(), None)],
        )
        .await
        .unwrap();
    let group = store
        .assign_group(
            &followed_up,
            CAUSE_VERIFIER_ID,
            GroupChoice::New {
                target: TargetId("app02".into()),
                cause: Cause::CleanStop,
                explained_by: Some(shutdown.id),
                opened_at: started(),
            },
        )
        .await
        .unwrap();
    assert!(store
        .mark_followup_sent(group.id, detected())
        .await
        .unwrap());

    // The new process.
    let (host, feed) = spawn(
        store.clone(),
        NotifierSet::new(vec![phone.clone() as Arc<dyn Notifier>]),
        vec![Arc::new(CauseVerifier::default())],
    );
    assert!(
        eventually(|| async { store.pending_diagnoses().await.unwrap().is_empty() }).await,
        "a diagnosis is still pending after the restart: {:?}",
        store.pending_diagnoses().await.unwrap()
    );
    let row = store
        .diagnosis(&interrupted, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .expect("the interrupted row");
    let v = row.verdict.expect("a verdict");
    assert_eq!(v.cause, Cause::Unknown);
    assert_eq!(v.evidence, vec!["diagnosis interrupted by a restart"]);

    // The retry path delivers the port alert again, and the uptime
    // incident of the same stop opens and joins the group already sent.
    feed.offer(opened(&followed_up));
    feed.offer(delivered(&followed_up, &[("recording", None)]));
    let uptime = IncidentRef {
        key: TargetKey::new(TargetId("app02".into()), "web-vitals", "uptime"),
        started_at: started(),
    };
    set_down(&store, &uptime.key).await;
    feed.offer(opened(&uptime));
    feed.offer(delivered(&uptime, &[("recording", None)]));
    assert!(
        eventually(|| async {
            store
                .diagnosis(&uptime, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|r| r.group == Some(group.id) && !r.delivered_to.is_empty())
        })
        .await,
        "the uptime incident never joined the group: {:?}",
        store.diagnosis(&uptime, CAUSE_VERIFIER_ID).await.unwrap()
    );
    settle().await;
    assert_eq!(
        follow_up_count(&phone),
        0,
        "the group was already followed up: {:?}",
        phone.sent()
    );
    host.stop().await;
}

#[tokio::test]
async fn a_reload_between_alert_and_follow_up_sends_only_to_current_opted_in_notifiers() {
    let store = Arc::new(FakeStore::new());
    let kept = Arc::new(RecordingNotifier::with_follow_ups().at_host("kept.example"));
    let removed = Arc::new(RecordingNotifier::with_follow_ups().at_host("removed.example"));
    let switched = Arc::new(RecordingNotifier::with_follow_ups().at_host("switched.example"));
    let notifiers = NotifierSet::new(vec![
        kept.clone() as Arc<dyn Notifier>,
        removed.clone(),
        switched.clone(),
    ]);
    let gate = Arc::new(tokio::sync::Notify::new());
    let (host, feed) = spawn(
        store.clone(),
        notifiers.clone(),
        vec![Arc::new(GatedVerifier { gate: gate.clone() })],
    );
    let inc = incident("port");
    set_down(&store, &inc.key).await;

    feed.offer(opened(&inc));
    feed.offer(delivered(
        &inc,
        &[
            ("recording", Some("kept.example")),
            ("recording", Some("removed.example")),
            ("recording", Some("switched.example")),
        ],
    ));
    assert!(
        eventually(|| async {
            store
                .diagnosis(&inc, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|r| r.delivered_to.len() == 3)
        })
        .await,
        "the delivery was never noted"
    );

    // A settings save: one webhook removed, one with its switch now off,
    // and a new one that never took this incident's alert.
    let switched_off = Arc::new(RecordingNotifier::new().at_host("switched.example"));
    let added = Arc::new(RecordingNotifier::with_follow_ups().at_host("added.example"));
    notifiers.replace(vec![
        kept.clone() as Arc<dyn Notifier>,
        switched_off.clone(),
        added.clone(),
    ]);
    gate.notify_one();

    assert!(
        eventually(|| async { follow_up_count(&kept) > 0 }).await,
        "the kept notifier got no follow-up"
    );
    settle().await;
    assert_eq!(follow_up_count(&kept), 1);
    assert_eq!(follow_up_count(&removed), 0, "removed by the reload");
    assert_eq!(follow_up_count(&switched), 0, "replaced by the reload");
    assert_eq!(follow_up_count(&switched_off), 0, "its switch is off now");
    assert_eq!(follow_up_count(&added), 0, "it never took the alert");
    host.stop().await;
}
