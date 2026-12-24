//! The diagnosis host diagnoses an outage with the target as published now,
//! not with the copy the probe task was spawned with.
//!
//! Rationale: a save that changes only a target's scope leaves
//! its probe task running (a respawn would discard its progress toward its
//! thresholds), so the target a task offers in `Opened` can be older than
//! the one `reload` published. The scope saved from the form must be the
//! one diagnosed at the next outage, in both directions.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beacon_core::cause::{CauseVerifier, CAUSE_VERIFIER_ID};
use beacon_core::diagnosis::{
    Cause, ChangeAction, ChangeEvent, Fact, IncidentRef, Scope, ScopeItem, Verdict,
};
use beacon_core::diagnosis_host::{
    DiagnosisConfig, DiagnosisDeps, DiagnosisEvent, DiagnosisFeed, DiagnosisHost,
};
use beacon_core::domain::{HealthState, Target, TargetId, TargetKey, TargetState};
use beacon_core::evidence::{Diagnoser, EvidenceSources};
use beacon_core::notify::NotifierSet;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeChangeSource, FakeFactSource, FakeStore};
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

const GUEST: &str = "proxmox:pve1/ct/101";
const NO_SCOPE: &str = "scope: the target names nothing behind it";

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn started() -> DateTime<Utc> {
    at("2026-11-03T09:00:00Z")
}

fn detected() -> DateTime<Utc> {
    at("2026-11-03T09:02:00Z")
}

/// `app02`, with the guest `pve1/ct/101` behind it.
fn behind_guest() -> Target {
    let mut t = without_scope();
    t.scope = Scope {
        items: vec![ScopeItem::parse_guest("pve1/ct/101").unwrap()],
    };
    t
}

/// `app02`, with nothing named behind it.
fn without_scope() -> Target {
    let mut t = sample_target();
    t.id = TargetId("app02".into());
    t.name = "App02".into();
    t.scope = Scope::default();
    t
}

fn incident(target: &Target) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(target.id.clone(), "web-vitals", "uptime"),
        started_at: started(),
    }
}

/// Proxmox's view of the guest: shut down by root@pam half a minute before
/// the incident began, not running now.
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

/// A host over `published`, as `reload` leaves the list.
fn spawn(published: Vec<Target>) -> (Arc<FakeStore>, DiagnosisHost, DiagnosisFeed) {
    let store = Arc::new(FakeStore::new());
    let verifier: Vec<Arc<dyn Diagnoser>> = vec![Arc::new(CauseVerifier::default())];
    let deps = DiagnosisDeps {
        store: store.clone() as Arc<dyn Store>,
        notifiers: NotifierSet::new(vec![]),
        sources: clean_stop_sources(),
        diagnosers: verifier,
        targets: Arc::new(tokio::sync::RwLock::new(published)),
        availability: Arc::new(availability),
    };
    let (host, feed) =
        DiagnosisHost::spawn(deps, DiagnosisConfig::default(), &CancellationToken::new());
    (store, host, feed)
}

/// The `Opened` a task spawned with `offered` sends.
fn opened(offered: &Target, incident: &IncidentRef) -> DiagnosisEvent {
    DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: offered.clone(),
        reason: Some("connection refused".into()),
        opened_from_unknown: false,
        detected_at: detected(),
    }
}

async fn set_state(store: &FakeStore, key: &TargetKey, state: HealthState) {
    let mut s = TargetState::unknown(started());
    s.state = state;
    s.since = started();
    store.save_state(key, &s).await.unwrap();
}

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

/// Offer `offered`'s `Opened` to a host over `published`; the verdict.
async fn diagnose(published: Vec<Target>, offered: &Target) -> Verdict {
    let (store, host, feed) = spawn(published);
    let inc = incident(offered);
    set_state(&store, &inc.key, HealthState::Down).await;
    feed.offer(opened(offered, &inc));
    assert!(
        eventually(|| finished(&store, &inc)).await,
        "the diagnosis never finished"
    );
    let verdict = store
        .diagnosis(&inc, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .expect("a diagnosis row")
        .verdict
        .expect("a verdict");
    host.stop().await;
    verdict
}

fn says_no_scope(verdict: &Verdict) -> bool {
    verdict.evidence.iter().any(|e| e.starts_with(NO_SCOPE))
}

#[tokio::test]
async fn a_scope_saved_after_the_task_started_is_the_one_diagnosed() {
    let verdict = diagnose(vec![behind_guest()], &without_scope()).await;

    assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
    assert!(!says_no_scope(&verdict), "{:?}", verdict.evidence);
}

#[tokio::test]
async fn a_scope_removed_after_the_task_started_is_no_longer_diagnosed() {
    let verdict = diagnose(vec![without_scope()], &behind_guest()).await;

    assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
    assert!(says_no_scope(&verdict), "{:?}", verdict.evidence);
}

// Positive control: passes before the fix too.
#[tokio::test]
async fn a_target_no_longer_published_is_diagnosed_as_offered() {
    let verdict = diagnose(vec![], &behind_guest()).await;

    assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
}
