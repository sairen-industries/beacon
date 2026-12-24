//! `/api/incidents` and `/api/timeline` carry each incident's cause.
//!
//! Rationale (cause verifier, plan Task 15): an availability Down says that
//! a target stopped answering, not why. Once the diagnosis host has stored a
//! verdict, the incident lists show it: the category, its evidence lines,
//! the change events behind it, the other targets that went down with it
//! and the operator's answer. An incident with no diagnosis (no scope, an
//! older incident, a metric that is not an availability check, a BEACON
//! fault) carries `cause: null`, so a client can tell "not diagnosed" from
//! "diagnosed as unknown". The change events listed are the one that
//! explains the incident plus those in the target's scope within the
//! evidence window before it began; nothing from another scope or from
//! after the start, so the list is the evidence and not a log.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::diagnosis::{
    Cause, ChangeAction, ChangeEvent, CoFailure, IncidentRef, Scope, ScopeItem, Verdict,
};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::{GroupChoice, Store};
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, SubsecRound, Utc};
use serde_json::{json, Value};

const CV: &str = "cause-verifier";

/// A plugin "p" with one metric "m" that applies to every target.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(
            ScriptedMetric::new(vec![Outcome::Up { status: 200 }]).with_id("m"),
        )]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// A target named `name` whose scope is the guest `guest`, when given.
fn target(name: &str, guest: Option<&str>) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.scope = Scope {
        items: guest
            .map(|g| vec![ScopeItem::parse_guest(g).unwrap()])
            .unwrap_or_default(),
    };
    t
}

fn app(store: &Arc<FakeStore>, targets: Vec<Target>) -> axum::Router {
    let store: Arc<dyn Store> = store.clone();
    test_router_with(store, targets, vec![Arc::new(P)], None)
}

/// Now minus `minutes`, in whole seconds as the store keeps times.
fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now().trunc_subsecs(0) - Duration::minutes(minutes)
}

fn key(target: &str) -> TargetKey {
    TargetKey::new(TargetId(target.into()), "p", "m")
}

async fn down(store: &FakeStore, target: &str, at: DateTime<Utc>) {
    store
        .record_change(
            &key(target),
            &RecordedChange::State {
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(DownReason::BadStatus(503)),
                at,
            },
        )
        .await
        .unwrap();
}

async fn up(store: &FakeStore, target: &str, at: DateTime<Utc>) {
    store
        .record_change(
            &key(target),
            &RecordedChange::State {
                from: HealthState::Down,
                to: HealthState::Up,
                reason: None,
                at,
            },
        )
        .await
        .unwrap();
}

fn event(
    at: DateTime<Utc>,
    action: ChangeAction,
    actor: Option<&str>,
    summary: &str,
    link: &str,
    scope: &str,
) -> ChangeEvent {
    ChangeEvent {
        at,
        source: "proxmox".into(),
        action,
        actor: actor.map(str::to_string),
        summary: summary.into(),
        link: link.into(),
        scope: scope.into(),
    }
}

/// Store `verdict` as the cause verifier's finished diagnosis of the
/// incident, in a new group of its own.
async fn diagnose(store: &FakeStore, incident: &IncidentRef, verdict: Verdict) {
    store
        .open_diagnosis(incident, CV, incident.started_at + Duration::seconds(60))
        .await
        .unwrap();
    let cause = verdict.cause;
    let explained_by = verdict.explained_by;
    store
        .finish_diagnosis(incident, CV, &verdict)
        .await
        .unwrap();
    store
        .assign_group(
            incident,
            CV,
            GroupChoice::New {
                target: incident.key.target.clone(),
                cause,
                explained_by,
                opened_at: incident.started_at,
            },
        )
        .await
        .unwrap();
}

/// Whole Unix seconds of an RFC 3339 JSON string.
fn secs(v: &Value) -> i64 {
    DateTime::parse_from_rfc3339(v.as_str().unwrap_or_else(|| panic!("{v} is a time")))
        .unwrap()
        .timestamp()
}

async fn incidents(app: &axum::Router) -> Vec<Value> {
    let res = test_get(app, "/api/incidents").await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    body.as_array().unwrap().clone()
}

fn find<'a>(list: &'a [Value], target: &str) -> &'a Value {
    list.iter()
        .find(|i| i["target"] == target)
        .unwrap_or_else(|| panic!("no incident for {target} in {list:?}"))
}

#[tokio::test]
async fn an_incident_lists_its_cause_evidence_and_changes() {
    let store = Arc::new(FakeStore::new());
    let start = ago(60);
    down(&store, "app02", start).await;
    let guest = "proxmox:pve1/ct/101";

    store
        .record_change_events(&[
            // Too old to be listed: outside the evidence window and not the
            // event that explains the incident.
            event(
                start - Duration::minutes(40),
                ChangeAction::Start,
                Some("root@pam"),
                "CT 105 started",
                "UPID:old",
                guest,
            ),
            // The explaining event, older than the evidence window (an
            // incident opened from Unknown waives it): listed because it is
            // `explained_by`.
            event(
                start - Duration::minutes(15),
                ChangeAction::Shutdown,
                Some("root@pam"),
                "CT 105 shut down",
                "UPID:shutdown",
                guest,
            ),
            // In scope and inside the window: listed.
            event(
                start - Duration::minutes(3),
                ChangeAction::Migrate,
                None,
                "CT 105 migration checked",
                "UPID:migrate",
                guest,
            ),
            // Inside the window but another guest's: not listed.
            event(
                start - Duration::minutes(2),
                ChangeAction::Stop,
                Some("root@pam"),
                "CT 999 stopped",
                "UPID:other",
                "proxmox:pve/ct/999",
            ),
            // After the incident began: not listed.
            event(
                start + Duration::minutes(5),
                ChangeAction::Start,
                Some("root@pam"),
                "CT 105 started again",
                "UPID:after",
                guest,
            ),
        ])
        .await
        .unwrap();
    let stored = store
        .change_events_in(
            &[guest.to_string()],
            start - Duration::hours(1),
            start + Duration::hours(1),
        )
        .await
        .unwrap();
    let shutdown = stored
        .iter()
        .find(|e| e.event.link == "UPID:shutdown")
        .unwrap()
        .id;

    let evidence = vec![
        "proxmox: CT 105 was shut down by root@pam".to_string(),
        "proxmox: CT 105 is stopped".to_string(),
    ];
    diagnose(
        &store,
        &IncidentRef {
            key: key("app02"),
            started_at: start,
        },
        Verdict {
            cause: Cause::CleanStop,
            evidence: evidence.clone(),
            explained_by: Some(shutdown),
            shared_with: vec![CoFailure {
                target: TargetId("ha".into()),
                target_name: "home-automation".into(),
                started_at: start + Duration::seconds(30),
            }],
            planned_until: None,
        },
    )
    .await;

    // A second target whose diagnosis is still being worked on.
    let busy_start = ago(1);
    down(&store, "nas", busy_start).await;
    store
        .open_diagnosis(
            &IncidentRef {
                key: key("nas"),
                started_at: busy_start,
            },
            CV,
            busy_start,
        )
        .await
        .unwrap();

    let list = incidents(&app(
        &store,
        vec![
            target("app02", Some("pve1/ct/101")),
            target("nas", Some("pve/ct/106")),
        ],
    ))
    .await;

    let cause = &find(&list, "app02")["cause"];
    assert_eq!(cause["cause"], "clean_stop", "{cause}");
    assert_eq!(cause["pending"], false, "{cause}");
    assert_eq!(cause["evidence"], json!(evidence), "{cause}");
    assert_eq!(cause["also_down"], json!(["home-automation"]), "{cause}");
    assert!(cause["answer"].is_null(), "unanswered: {cause}");
    let changes = cause["changes"].as_array().unwrap();
    let summaries: Vec<&str> = changes
        .iter()
        .map(|c| c["summary"].as_str().unwrap())
        .collect();
    assert_eq!(
        summaries,
        vec!["CT 105 shut down", "CT 105 migration checked"],
        "the explaining event and the in-window one, oldest first: {cause}"
    );
    let first = &changes[0];
    assert_eq!(
        secs(&first["at"]),
        (start - Duration::minutes(15)).timestamp()
    );
    assert_eq!(first["source"], "proxmox");
    assert_eq!(first["action"], "shutdown");
    assert_eq!(first["actor"], "root@pam");
    assert!(changes[1]["actor"].is_null(), "{cause}");
    assert_eq!(changes[1]["action"], "migrate");

    let busy = &find(&list, "nas")["cause"];
    assert_eq!(busy["pending"], true, "{busy}");
    assert_eq!(busy["cause"], "unknown", "{busy}");
    assert_eq!(busy["evidence"], json!([]), "{busy}");
    assert_eq!(busy["changes"], json!([]), "{busy}");
}

/// A guest BEACON met already off: the explaining shutdown is nine days
/// older than the incident, past the 7-day lookback the API used to read
/// over. It is the event the verdict names, so it is listed. Found live
/// on 2026-11-10 with the App02 (merge bar 2).
#[tokio::test]
async fn an_explaining_event_older_than_the_lookback_is_still_listed() {
    let store = Arc::new(FakeStore::new());
    let start = ago(60);
    down(&store, "app02", start).await;
    let guest = "proxmox:pve1/ct/101";
    store
        .record_change_events(&[
            event(
                start - Duration::days(12),
                ChangeAction::Start,
                Some("root@pam"),
                "CT 105 started",
                "UPID:start-old",
                guest,
            ),
            event(
                start - Duration::days(9),
                ChangeAction::Shutdown,
                Some("root@pam"),
                "CT 105 shut down",
                "UPID:shutdown-old",
                guest,
            ),
        ])
        .await
        .unwrap();
    let shutdown = store
        .change_events_in(&[guest.to_string()], start - Duration::days(30), start)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.event.link == "UPID:shutdown-old")
        .unwrap()
        .id;
    diagnose(
        &store,
        &IncidentRef {
            key: key("app02"),
            started_at: start,
        },
        Verdict {
            cause: Cause::CleanStop,
            evidence: vec!["proxmox: CT 105 was shut down by root@pam".to_string()],
            explained_by: Some(shutdown),
            shared_with: Vec::new(),
            planned_until: None,
        },
    )
    .await;

    let list = incidents(&app(&store, vec![target("app02", Some("pve1/ct/101"))])).await;
    let cause = &find(&list, "app02")["cause"];
    assert_eq!(cause["cause"], "clean_stop", "{cause}");
    let changes = cause["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "only the explaining event: {cause}");
    assert_eq!(changes[0]["summary"], "CT 105 shut down");
    assert_eq!(changes[0]["actor"], "root@pam");
    assert_eq!(
        secs(&changes[0]["at"]),
        (start - Duration::days(9)).timestamp()
    );
}

#[tokio::test]
async fn an_incident_without_a_diagnosis_has_no_cause() {
    let store = Arc::new(FakeStore::new());
    let start = ago(30);
    down(&store, "api", start).await;
    // A row from another diagnoser is not the cause verifier's verdict.
    let other = IncidentRef {
        key: key("api"),
        started_at: start,
    };
    store
        .open_diagnosis(&other, "other", start + Duration::seconds(60))
        .await
        .unwrap();

    let list = incidents(&app(&store, vec![target("api", Some("pve1/ct/101"))])).await;
    let i = find(&list, "api");
    let fields = i.as_object().unwrap();
    assert!(
        fields.contains_key("cause"),
        "the field is always present: {i}"
    );
    assert!(fields["cause"].is_null(), "no diagnosis, no cause: {i}");
}

#[tokio::test]
async fn the_timeline_marks_incidents_with_their_cause() {
    let store = Arc::new(FakeStore::new());
    let (first, recovered, second) = (ago(300), ago(240), ago(20));
    down(&store, "app02", first).await;
    up(&store, "app02", recovered).await;
    down(&store, "app02", second).await;
    diagnose(
        &store,
        &IncidentRef {
            key: key("app02"),
            started_at: first,
        },
        Verdict {
            cause: Cause::Crash,
            evidence: vec!["docker: app02 exited 139".into()],
            explained_by: None,
            shared_with: Vec::new(),
            planned_until: None,
        },
    )
    .await;

    let res = test_get(
        &app(&store, vec![target("app02", Some("pve1/ct/101"))]),
        "/api/timeline?range=24h",
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let metric = &body["targets"][0]["metrics"][0];
    let marks = metric["incidents"]
        .as_array()
        .unwrap_or_else(|| panic!("the metric lists its incidents: {metric}"));
    assert_eq!(marks.len(), 2, "{metric}");
    assert_eq!(secs(&marks[0]["started_at"]), first.timestamp());
    assert_eq!(marks[0]["cause"], "crash", "{metric}");
    assert_eq!(secs(&marks[1]["started_at"]), second.timestamp());
    assert!(marks[1]["cause"].is_null(), "not diagnosed: {metric}");
}
