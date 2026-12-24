//! The store keeps each incident's diagnosis, the notifiers its alert
//! reached, the groups incidents share, each group's one follow-up and the
//! operator's answer.
//!
//! Rationale (cause verifier, plan Task 7): the diagnosis host runs once per
//! incident, sends at most one follow-up per group across races and
//! restarts, and applies an answer to every incident one cause explains.
//! Each of those promises rests on a store call, so each is pinned here.
//! The real store and the fake the host tests run on must agree, so every
//! scenario but the race runs against both; the race is the real store's
//! (`UPDATE ... WHERE followup_sent_at IS NULL`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::diagnosis::{
    Answer, AnswerRecord, Cause, ChangeAction, ChangeEvent, CoFailure, IncidentRef, Verdict,
};
use beacon_core::domain::{DownReason, HealthState, RecordedChange, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{GroupChoice, Store, StoreError};
use beacon_core::testing::FakeStore;
use chrono::{DateTime, TimeZone, Utc};

const CV: &str = "cause-verifier";

fn t(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
}

fn incident(target: &str, metric: &str, at: DateTime<Utc>) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(TargetId(target.into()), "p", metric),
        started_at: at,
    }
}

fn verdict(cause: Cause) -> Verdict {
    Verdict {
        cause,
        evidence: Vec::new(),
        explained_by: None,
        shared_with: Vec::new(),
        planned_until: None,
    }
}

fn new_group(target: &str, cause: Cause, explained_by: Option<i64>, at: i64) -> GroupChoice {
    GroupChoice::New {
        target: TargetId(target.into()),
        cause,
        explained_by,
        opened_at: t(at),
    }
}

fn stores() -> Vec<(&'static str, Arc<dyn Store>, tempfile::TempDir)> {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    vec![
        ("sqlite", Arc::new(sqlite), dir),
        (
            "fake",
            Arc::new(FakeStore::new()),
            tempfile::tempdir().unwrap(),
        ),
    ]
}

#[tokio::test]
async fn a_diagnosis_opens_once() {
    for (name, store, _dir) in stores() {
        let app02 = incident("app02", "uptime", t(100));
        assert!(
            store.open_diagnosis(&app02, CV, t(130)).await.unwrap(),
            "{name}: the first open creates the row"
        );
        assert!(
            !store.open_diagnosis(&app02, CV, t(190)).await.unwrap(),
            "{name}: a second open of the same incident creates nothing"
        );
        assert!(
            store.open_diagnosis(&app02, "other", t(130)).await.unwrap(),
            "{name}: another diagnoser has its own row"
        );

        let row = store.diagnosis(&app02, CV).await.unwrap().unwrap();
        assert!(row.pending, "{name}");
        assert_eq!(row.verdict, None, "{name}");
        assert_eq!(row.group, None, "{name}");
        assert!(row.delivered_to.is_empty(), "{name}");
        assert_eq!(
            row.detected_at,
            t(130),
            "{name}: the second open left the row as it was"
        );
        let pending: Vec<String> = store
            .pending_diagnoses()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.diagnoser)
            .collect();
        assert_eq!(pending, vec![CV.to_string(), "other".into()], "{name}");
    }
}

#[tokio::test]
async fn a_verdict_round_trips() {
    for (name, store, _dir) in stores() {
        let app02 = incident("app02", "uptime", t(100));
        let later = incident("shop", "ping", t(200));
        store.open_diagnosis(&app02, CV, t(130)).await.unwrap();
        store.open_diagnosis(&later, CV, t(230)).await.unwrap();
        let full = Verdict {
            cause: Cause::Planned,
            evidence: vec![
                "proxmox: shutdown of pve1/ct/101 by root@pam at 23:16:25".into(),
                "proxmox: no answer within 5 s".into(),
            ],
            explained_by: Some(42),
            shared_with: vec![
                CoFailure {
                    target: TargetId("shop".into()),
                    target_name: "Shop".into(),
                    started_at: t(95),
                },
                CoFailure {
                    target: TargetId("web".into()),
                    target_name: "Web".into(),
                    started_at: t(101),
                },
            ],
            planned_until: Some(t(900)),
        };
        store.finish_diagnosis(&app02, CV, &full).await.unwrap();

        let row = store.diagnosis(&app02, CV).await.unwrap().unwrap();
        assert_eq!(row.verdict, Some(full.clone()), "{name}");
        assert!(!row.pending, "{name}: a finished row is not pending");
        assert_eq!(row.incident, app02, "{name}");
        assert_eq!(row.diagnoser, CV, "{name}");

        let pending: Vec<IncidentRef> = store
            .pending_diagnoses()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.incident)
            .collect();
        assert_eq!(pending, vec![later.clone()], "{name}");
        let since: Vec<IncidentRef> = store
            .diagnoses_since(t(100))
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.incident)
            .collect();
        assert_eq!(since, vec![app02.clone(), later.clone()], "{name}");
        let since: Vec<IncidentRef> = store
            .diagnoses_since(t(101))
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.incident)
            .collect();
        assert_eq!(since, vec![later], "{name}: by the incident's start");

        // Finishing again replaces the verdict.
        store
            .finish_diagnosis(&app02, CV, &verdict(Cause::Unknown))
            .await
            .unwrap();
        let row = store.diagnosis(&app02, CV).await.unwrap().unwrap();
        assert_eq!(row.verdict, Some(verdict(Cause::Unknown)), "{name}");

        let never = incident("nobody", "uptime", t(100));
        let err = store.finish_diagnosis(&never, CV, &full).await.unwrap_err();
        assert!(matches!(err, StoreError::NotFound(_)), "{name}: {err:?}");
    }
}

#[tokio::test]
async fn delivered_notifiers_accumulate() {
    for (name, store, _dir) in stores() {
        let app02 = incident("app02", "uptime", t(100));
        store.open_diagnosis(&app02, CV, t(130)).await.unwrap();
        let webhook = ("webhook".to_string(), Some("hooks.example".to_string()));
        let email = ("email".to_string(), None);
        let text = ("text".to_string(), Some("sms.example".to_string()));
        store
            .note_delivered(&app02, CV, &[webhook.clone(), email.clone()])
            .await
            .unwrap();
        store
            .note_delivered(&app02, CV, &[email.clone(), text.clone()])
            .await
            .unwrap();

        let row = store.diagnosis(&app02, CV).await.unwrap().unwrap();
        assert_eq!(
            row.delivered_to,
            vec![webhook.clone(), email, text],
            "{name}: a union, in first-noted order"
        );

        let never = incident("nobody", "uptime", t(100));
        let err = store
            .note_delivered(&never, CV, &[webhook])
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::NotFound(_)), "{name}: {err:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_follow_up_is_marked_sent_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(&dir.path().join("beacon.db")).unwrap());
    let app02 = incident("app02", "uptime", t(100));
    store.open_diagnosis(&app02, CV, t(130)).await.unwrap();
    let group = store
        .assign_group(
            &app02,
            CV,
            new_group("app02", Cause::CleanStop, Some(7), 100),
        )
        .await
        .unwrap();

    let (a, b) = (Arc::clone(&store), Arc::clone(&store));
    let id = group.id;
    let (first, second) = tokio::join!(
        tokio::spawn(async move { a.mark_followup_sent(id, t(200)).await.unwrap() }),
        tokio::spawn(async move { b.mark_followup_sent(id, t(201)).await.unwrap() }),
    );
    let told_to_send = [first.unwrap(), second.unwrap()];
    assert_eq!(
        told_to_send.iter().filter(|sent| **sent).count(),
        1,
        "exactly one racer is told to send: {told_to_send:?}"
    );
    let stored = store.group(id).await.unwrap().unwrap();
    assert!(
        stored.followup_sent_at == Some(t(200)) || stored.followup_sent_at == Some(t(201)),
        "{:?}",
        stored.followup_sent_at
    );
    assert!(
        !store.mark_followup_sent(id, t(300)).await.unwrap(),
        "a later call, as after a restart, is not told to send"
    );
    assert!(
        !store.mark_followup_sent(id + 100, t(300)).await.unwrap(),
        "nor is a call for a group that does not exist"
    );
}

#[tokio::test]
async fn a_group_is_found_by_explaining_event_across_targets() {
    for (name, store, _dir) in stores() {
        let app02 = incident("app02", "uptime", t(100));
        let shop = incident("shop", "ping", t(110));
        store.open_diagnosis(&app02, CV, t(130)).await.unwrap();
        store.open_diagnosis(&shop, CV, t(140)).await.unwrap();
        let group = store
            .assign_group(
                &app02,
                CV,
                new_group("app02", Cause::CleanStop, Some(7), 100),
            )
            .await
            .unwrap();

        // `opened_since` after the group opened, so only the explaining
        // event can match.
        let found = store
            .find_group(
                &TargetId("shop".into()),
                Cause::CleanStop,
                Some(7),
                t(10_000),
            )
            .await
            .unwrap();
        assert_eq!(
            found.map(|g| g.id),
            Some(group.id),
            "{name}: the same stop explains another target's incident"
        );
        let other_event = store
            .find_group(
                &TargetId("shop".into()),
                Cause::CleanStop,
                Some(8),
                t(10_000),
            )
            .await
            .unwrap();
        assert_eq!(other_event, None, "{name}: another event");
        let other_cause = store
            .find_group(&TargetId("shop".into()), Cause::Crash, Some(7), t(10_000))
            .await
            .unwrap();
        assert_eq!(other_cause, None, "{name}: the same event, another cause");

        let joined = store
            .assign_group(&shop, CV, GroupChoice::Join(group.id))
            .await
            .unwrap();
        assert_eq!(joined, group, "{name}");
        assert_eq!(
            store.diagnosis(&shop, CV).await.unwrap().unwrap().group,
            Some(group.id),
            "{name}"
        );
        assert_eq!(
            store.group_members(group.id).await.unwrap(),
            vec![app02, shop],
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_group_is_found_by_target_within_the_window_but_not_with_another_cause() {
    for (name, store, _dir) in stores() {
        let app02 = incident("app02", "uptime", t(100));
        store.open_diagnosis(&app02, CV, t(130)).await.unwrap();
        let group = store
            .assign_group(&app02, CV, new_group("app02", Cause::Crash, None, 100))
            .await
            .unwrap();
        let app02_id = TargetId("app02".into());

        let found = store
            .find_group(&app02_id, Cause::Crash, None, t(50))
            .await
            .unwrap();
        assert_eq!(
            found,
            Some(group.clone()),
            "{name}: same target, inside the window"
        );
        let at_the_edge = store
            .find_group(&app02_id, Cause::Crash, None, t(100))
            .await
            .unwrap();
        assert_eq!(
            at_the_edge.map(|g| g.id),
            Some(group.id),
            "{name}: opened_at >= opened_since"
        );
        let too_old = store
            .find_group(&app02_id, Cause::Crash, None, t(101))
            .await
            .unwrap();
        assert_eq!(too_old, None, "{name}: opened before the window");
        let other_cause = store
            .find_group(&app02_id, Cause::CleanStop, None, t(50))
            .await
            .unwrap();
        assert_eq!(other_cause, None, "{name}: another cause");
        let other_target = store
            .find_group(&TargetId("shop".into()), Cause::Crash, None, t(50))
            .await
            .unwrap();
        assert_eq!(other_target, None, "{name}: another target");

        let err = store
            .assign_group(&app02, CV, GroupChoice::Join(group.id + 100))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::NotFound(_)), "{name}: {err:?}");
        let never = incident("nobody", "uptime", t(100));
        let err = store
            .assign_group(&never, CV, new_group("nobody", Cause::Crash, None, 100))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::NotFound(_)), "{name}: {err:?}");
        assert_eq!(
            store
                .find_group(&TargetId("nobody".into()), Cause::Crash, None, t(0))
                .await
                .unwrap(),
            None,
            "{name}: a refused assignment opens no group"
        );
    }
}

#[tokio::test]
async fn an_answer_applies_to_the_group() {
    for (name, store, _dir) in stores() {
        let ping = incident("app02", "ping", t(100));
        let uptime = incident("app02", "uptime", t(101));
        store.open_diagnosis(&ping, CV, t(130)).await.unwrap();
        store.open_diagnosis(&uptime, CV, t(131)).await.unwrap();
        let group = store
            .assign_group(
                &ping,
                CV,
                new_group("app02", Cause::CleanStop, Some(7), 100),
            )
            .await
            .unwrap();
        let planned = AnswerRecord {
            answer: Answer::Planned,
            by: "ops".into(),
            at: t(500),
        };
        store.answer_group(group.id, &planned).await.unwrap();
        assert_eq!(
            store.group(group.id).await.unwrap().unwrap().answer,
            Some(planned.clone()),
            "{name}"
        );

        let joined = store
            .assign_group(&uptime, CV, GroupChoice::Join(group.id))
            .await
            .unwrap();
        assert_eq!(
            joined.answer,
            Some(planned),
            "{name}: an incident joining later shares the answer"
        );
        assert_eq!(
            store.group_members(group.id).await.unwrap(),
            vec![ping, uptime],
            "{name}"
        );

        let not_planned = AnswerRecord {
            answer: Answer::NotPlanned,
            by: "aaron".into(),
            at: t(600),
        };
        store.answer_group(group.id, &not_planned).await.unwrap();
        assert_eq!(
            store.group(group.id).await.unwrap().unwrap().answer,
            Some(not_planned.clone()),
            "{name}: answering again replaces the answer"
        );
        let err = store
            .answer_group(group.id + 100, &not_planned)
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::NotFound(_)), "{name}: {err:?}");
    }
}

/// Seconds since the epoch, `days` ago (and `secs` more).
fn ago(days: i64, secs: i64) -> DateTime<Utc> {
    let at = Utc::now() - chrono::Duration::days(days) - chrono::Duration::seconds(secs);
    Utc.timestamp_opt(at.timestamp(), 0).unwrap()
}

/// Task 6's prune rule, read back through the store's own calls, so the
/// fake that now keeps diagnoses and groups is held to it too.
#[tokio::test]
async fn prune_keeps_a_diagnosis_as_long_as_its_incident() {
    let keep = Duration::from_secs(90 * 86_400);
    for (name, store, _dir) in stores() {
        let down = |at| RecordedChange::State {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::ConnectRefused),
            at,
        };
        // `app02` went down 100 days ago and is still down; `shop` went down
        // and recovered before the cutoff; `web` went down yesterday.
        let app02 = incident("app02", "uptime", ago(100, 0));
        let shop = incident("shop", "uptime", ago(100, 60));
        let web = incident("web", "uptime", ago(1, 0));
        store
            .record_change(&app02.key, &down(app02.started_at))
            .await
            .unwrap();
        store
            .record_change(&shop.key, &down(shop.started_at))
            .await
            .unwrap();
        store
            .record_change(
                &shop.key,
                &RecordedChange::State {
                    from: HealthState::Down,
                    to: HealthState::Up,
                    reason: None,
                    at: ago(99, 0),
                },
            )
            .await
            .unwrap();
        let event = |link: &str, at| ChangeEvent {
            at,
            source: "proxmox".into(),
            action: ChangeAction::Shutdown,
            actor: Some("root@pam".into()),
            summary: "shutdown".into(),
            link: link.into(),
            scope: "proxmox:pve1/ct/101".into(),
        };
        store
            .record_change_events(&[
                event("explains-app02", ago(100, 30)),
                event("explains-nothing", ago(100, 90)),
            ])
            .await
            .unwrap();
        let explains = store
            .change_events_in(&["proxmox:pve1/ct/101".into()], ago(200, 0), Utc::now())
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.event.link == "explains-app02")
            .unwrap()
            .id;
        let mut groups = Vec::new();
        for (inc, cause, explained_by) in [
            (&app02, Cause::CleanStop, Some(explains)),
            (&shop, Cause::Crash, None),
            (&web, Cause::Unknown, None),
        ] {
            store.open_diagnosis(inc, CV, inc.started_at).await.unwrap();
            let choice = GroupChoice::New {
                target: inc.key.target.clone(),
                cause,
                explained_by,
                opened_at: inc.started_at,
            };
            groups.push(store.assign_group(inc, CV, choice).await.unwrap().id);
        }

        store.prune(keep).await.unwrap();

        assert!(
            store.diagnosis(&app02, CV).await.unwrap().is_some(),
            "{name}: the open incident keeps its diagnosis"
        );
        assert!(
            store.diagnosis(&web, CV).await.unwrap().is_some(),
            "{name}: a recent diagnosis stays"
        );
        assert_eq!(
            store.diagnosis(&shop, CV).await.unwrap(),
            None,
            "{name}: an incident closed before the cutoff loses its diagnosis"
        );
        let kept: Vec<bool> = {
            let mut kept = Vec::new();
            for id in &groups {
                kept.push(store.group(*id).await.unwrap().is_some());
            }
            kept
        };
        assert_eq!(
            kept,
            vec![true, false, true],
            "{name}: a group goes with its last diagnosis"
        );
        let links: Vec<String> = store
            .change_events_in(&["proxmox:pve1/ct/101".into()], ago(200, 0), Utc::now())
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event.link)
            .collect();
        assert_eq!(
            links,
            vec!["explains-app02".to_string()],
            "{name}: an event a kept group names stays"
        );
    }
}
