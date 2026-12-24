//! The store keeps change events once each, finds them by scope and time,
//! reads one key's state changes and one target's own silences, and prunes
//! the cause verifier's rows as long as it keeps state changes.
//!
//! Rationale (cause verifier, plan Task 6): a diagnosis reads exactly these.
//! A Proxmox task read on every diagnosis must be stored once, or one stop
//! would count as many. A global silence says nothing about whether one
//! target's outage was planned, so it must never reach the evidence. The
//! real store and the fake the host tests run on must agree, so each
//! scenario runs against both.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::diagnosis::{ChangeAction, ChangeEvent};
use beacon_core::domain::{DownReason, HealthState, RecordedChange, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{NewSilence, Store};
use beacon_core::testing::FakeStore;
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::Connection;

fn t(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
}

fn event(scope: &str, at: DateTime<Utc>, link: &str) -> ChangeEvent {
    ChangeEvent {
        at,
        source: "proxmox".into(),
        action: ChangeAction::Shutdown,
        actor: Some("root@pam".into()),
        summary: format!("shutdown {scope}"),
        link: link.into(),
        scope: scope.into(),
    }
}

fn guest() -> String {
    "proxmox:pve1/ct/101".into()
}

fn docker() -> String {
    "docker:app01/media".into()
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
async fn the_same_task_read_twice_is_stored_once() {
    for (name, store, _dir) in stores() {
        let first = ChangeEvent {
            at: t(10) + chrono::Duration::milliseconds(750),
            ..event(&guest(), t(10), "UPID:pve:1")
        };
        store
            .record_change_events(&[first.clone(), event(&guest(), t(20), "UPID:pve:2")])
            .await
            .unwrap();
        // The same task read again (its summary reworded), beside a new one.
        let again = ChangeEvent {
            summary: "read again".into(),
            ..first.clone()
        };
        store
            .record_change_events(&[again, event(&guest(), t(30), "UPID:pve:3")])
            .await
            .unwrap();
        // The same link from another source is another event.
        let docker_twin = ChangeEvent {
            source: "docker".into(),
            ..event(&guest(), t(40), "UPID:pve:1")
        };
        store.record_change_events(&[docker_twin]).await.unwrap();

        let found = store
            .change_events_in(&[guest()], t(0), t(100))
            .await
            .unwrap();
        let links: Vec<(&str, &str)> = found
            .iter()
            .map(|e| (e.event.source.as_str(), e.event.link.as_str()))
            .collect();
        assert_eq!(
            links,
            vec![
                ("proxmox", "UPID:pve:1"),
                ("proxmox", "UPID:pve:2"),
                ("proxmox", "UPID:pve:3"),
                ("docker", "UPID:pve:1"),
            ],
            "{name}"
        );
        assert_eq!(
            found[0].event,
            ChangeEvent {
                at: t(10),
                ..first.clone()
            },
            "{name}: the first copy is kept, its time in whole seconds"
        );
        let mut ids: Vec<i64> = found.iter().map(|e| e.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), 4, "{name}: each row has its own id");
    }
}

#[tokio::test]
async fn events_are_found_by_scope_and_window() {
    for (name, store, _dir) in stores() {
        let kill = ChangeEvent {
            source: "docker".into(),
            action: ChangeAction::Kill {
                signal: "TERM".into(),
            },
            actor: None,
            ..event(&docker(), t(20), "docker:kill:20")
        };
        store
            .record_change_events(&[
                event(&guest(), t(30), "c"),
                event(&guest(), t(10), "a"),
                kill.clone(),
                event(&guest(), t(20), "b"),
                event("proxmox:pve/ct/999", t(20), "elsewhere"),
            ])
            .await
            .unwrap();

        let in_window = store
            .change_events_in(&[guest()], t(20), t(30))
            .await
            .unwrap();
        let links: Vec<&str> = in_window.iter().map(|e| e.event.link.as_str()).collect();
        assert_eq!(links, vec!["b", "c"], "{name}: both ends included, by time");

        let both = store
            .change_events_in(&[guest(), docker()], t(0), t(25))
            .await
            .unwrap();
        let links: Vec<&str> = both.iter().map(|e| e.event.link.as_str()).collect();
        assert_eq!(
            links,
            vec!["a", "docker:kill:20", "b"],
            "{name}: by time, then in the order stored"
        );
        assert_eq!(both[1].event, kill, "{name}: every field reads back");

        assert!(
            store
                .change_events_in(&[], t(0), t(100))
                .await
                .unwrap()
                .is_empty(),
            "{name}: no scope, no events"
        );
        assert!(
            store
                .change_events_in(&[guest()], t(31), t(100))
                .await
                .unwrap()
                .is_empty(),
            "{name}: nothing after the last"
        );
    }
}

#[tokio::test]
async fn target_silences_never_include_a_global_silence() {
    for (name, store, _dir) in stores() {
        let silence = |target: Option<&str>, from: i64, to: i64| NewSilence {
            target: target.map(|t| TargetId(t.into())),
            starts_at: t(from),
            ends_at: t(to),
            reason: Some(format!("{target:?} {from}..{to}")),
            created_at: t(-100),
        };
        // Every target, 0..100: active through the window, never returned.
        store.add_silence(&silence(None, 0, 100)).await.unwrap();
        let own = store
            .add_silence(&silence(Some("shop"), 10, 50))
            .await
            .unwrap();
        store
            .add_silence(&silence(Some("other"), 0, 100))
            .await
            .unwrap();
        // Ended exactly as the window opens, and starting exactly as it closes.
        store
            .add_silence(&silence(Some("shop"), 0, 20))
            .await
            .unwrap();
        store
            .add_silence(&silence(Some("shop"), 30, 90))
            .await
            .unwrap();

        let found = store
            .target_silences(&TargetId("shop".into()), t(20), t(30))
            .await
            .unwrap();
        assert_eq!(found, vec![own], "{name}");
    }
}

#[tokio::test]
async fn key_changes_returns_only_that_key_in_order() {
    for (name, store, _dir) in stores() {
        let shop = TargetKey::new(TargetId("shop".into()), "p", "uptime");
        let shop_tls = TargetKey::new(TargetId("shop".into()), "p", "tls");
        let other = TargetKey::new(TargetId("other".into()), "p", "uptime");
        let state = |from, to, at| RecordedChange::State {
            from,
            to,
            reason: (to == HealthState::Down).then_some(DownReason::ConnectRefused),
            at,
        };
        use HealthState::{Degraded, Down, Up};
        store
            .record_change(&shop, &state(Up, Down, t(1)))
            .await
            .unwrap();
        store
            .record_change(&shop, &state(Down, Degraded, t(10)))
            .await
            .unwrap();
        store
            .record_change(&other, &state(Up, Down, t(12)))
            .await
            .unwrap();
        store
            .record_change(&shop_tls, &state(Up, Down, t(12)))
            .await
            .unwrap();
        store
            .record_change(
                &shop,
                &RecordedChange::FaultOpened {
                    reason: "probe runner unavailable".into(),
                    at: t(20),
                },
            )
            .await
            .unwrap();
        // Same second as the next: kept in the order recorded.
        store
            .record_change(&shop, &state(Degraded, Down, t(30)))
            .await
            .unwrap();
        store
            .record_change(&shop, &state(Down, Up, t(30)))
            .await
            .unwrap();

        let rows = store.key_changes(&shop, t(10)).await.unwrap();
        assert!(rows.iter().all(|r| r.key == shop), "{name}: {rows:?}");
        let changes: Vec<RecordedChange> = rows.into_iter().map(|r| r.change).collect();
        assert_eq!(
            changes,
            vec![
                state(Down, Degraded, t(10)),
                RecordedChange::FaultOpened {
                    reason: "probe runner unavailable".into(),
                    at: t(20),
                },
                state(Degraded, Down, t(30)),
                state(Down, Up, t(30)),
            ],
            "{name}: from `since` on, nothing read back from before it"
        );
    }
}

/// Seconds since the epoch, `days` ago (and `secs` more).
fn ago(days: i64, secs: i64) -> DateTime<Utc> {
    let at = Utc::now() - chrono::Duration::days(days) - chrono::Duration::seconds(secs);
    Utc.timestamp_opt(at.timestamp(), 0).unwrap()
}

#[tokio::test]
async fn prune_keeps_change_events_as_long_as_state_changes() {
    let keep = Duration::from_secs(90 * 86_400);
    for (name, store, _dir) in stores() {
        store
            .record_change_events(&[
                event(&guest(), ago(100, 0), "old"),
                event(&guest(), ago(1, 0), "recent"),
            ])
            .await
            .unwrap();
        let removed = store.prune(keep).await.unwrap();
        assert_eq!(removed, 1, "{name}: the old event is counted");
        let left = store
            .change_events_in(&[guest()], ago(200, 0), Utc::now())
            .await
            .unwrap();
        let links: Vec<&str> = left.iter().map(|e| e.event.link.as_str()).collect();
        assert_eq!(links, vec!["recent"], "{name}");
    }
}

#[tokio::test]
async fn prune_keeps_the_diagnosis_of_an_incident_still_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    let store = SqliteStore::open(&path).unwrap();
    let open = TargetKey::new(TargetId("app02".into()), "p", "uptime");
    let closed = TargetKey::new(TargetId("shop".into()), "p", "uptime");
    let down = |at| RecordedChange::State {
        from: HealthState::Up,
        to: HealthState::Down,
        reason: Some(DownReason::ConnectRefused),
        at,
    };
    // `app02` went down 100 days ago and is still down; `shop` went down and
    // recovered before the cutoff.
    store
        .record_change(&open, &down(ago(100, 0)))
        .await
        .unwrap();
    store
        .record_change(&closed, &down(ago(100, 60)))
        .await
        .unwrap();
    store
        .record_change(
            &closed,
            &RecordedChange::State {
                from: HealthState::Down,
                to: HealthState::Up,
                reason: None,
                at: ago(99, 0),
            },
        )
        .await
        .unwrap();
    store
        .record_change_events(&[
            event(&guest(), ago(100, 30), "explains-app02"),
            event(&guest(), ago(100, 90), "explains-nothing"),
        ])
        .await
        .unwrap();
    let explains = store
        .change_events_in(&[guest()], ago(200, 0), Utc::now())
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.event.link == "explains-app02")
        .unwrap()
        .id;
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO diagnosis_groups (id, target_id, cause, explained_by, opened_at)
                 VALUES (1, 'app02', 'clean_stop', ?1, ?2),
                        (2, 'shop', 'crash', NULL, ?3),
                        (3, 'web', 'unknown', NULL, ?4)",
            rusqlite::params![
                explains,
                ago(100, 0).timestamp(),
                ago(100, 60).timestamp(),
                ago(1, 0).timestamp(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO diagnoses (target_id, plugin_id, metric_id, started_at, diagnoser,
                                    pending, group_id, detected_at)
                 VALUES ('app02', 'p', 'uptime', ?1, 'cause', 0, 1, ?1),
                        ('shop', 'p', 'uptime', ?2, 'cause', 0, 2, ?2)",
            rusqlite::params![ago(100, 0).timestamp(), ago(100, 60).timestamp()],
        )
        .unwrap();
    }

    store.prune(Duration::from_secs(90 * 86_400)).await.unwrap();

    let conn = Connection::open(&path).unwrap();
    let diagnosed: Vec<String> = conn
        .prepare("SELECT target_id FROM diagnoses ORDER BY target_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        diagnosed,
        vec!["app02"],
        "the open incident keeps its diagnosis"
    );
    let groups: Vec<i64> = conn
        .prepare("SELECT id FROM diagnosis_groups ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(groups, vec![1, 3], "a group goes with its last diagnosis");
    let events: Vec<String> = conn
        .prepare("SELECT link FROM change_events ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        events,
        vec!["explains-app02"],
        "an event a kept group names stays"
    );
}
