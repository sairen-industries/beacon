//! State changes are stored as they happen and read back from the opening of
//! any incident or BEACON fault still open at the start of the window.
//!
//! Rationale (row 4.12): the home page's incidents and timeline are folded
//! from these rows, so an incident that began before the window must come
//! back with its real start, and two changes in one second must come back in
//! the order they happened, or an incident could close before it opens.
//! Every scenario runs against `SqliteStore` and `FakeStore`, so the fake the
//! scheduler tests use keeps the same selection rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::domain::{DownReason, HealthState, RecordedChange, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{DateTime, Duration, TimeZone, Utc};
use tempfile::TempDir;

use HealthState::{Degraded, Down, Unknown, Up};

/// `n` seconds after a fixed base time.
fn t(n: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + n, 0).unwrap()
}

fn key(target: &str, metric: &str) -> TargetKey {
    TargetKey::new(TargetId(target.into()), "p", metric)
}

fn state(from: HealthState, to: HealthState, n: i64) -> RecordedChange {
    let reason = (to == Down).then_some(DownReason::ConnectRefused);
    RecordedChange::State {
        from,
        to,
        reason,
        at: t(n),
    }
}

fn opened(n: i64) -> RecordedChange {
    RecordedChange::FaultOpened {
        reason: "probe runner unavailable".into(),
        at: t(n),
    }
}

fn resolved(n: i64) -> RecordedChange {
    RecordedChange::FaultResolved { at: t(n) }
}

/// One store under test; `_dir` keeps a SQLite file alive.
struct Subject {
    name: &'static str,
    store: Arc<dyn Store>,
    _dir: Option<TempDir>,
}

fn subjects() -> Vec<Subject> {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("changes.db")).unwrap();
    vec![
        Subject {
            name: "sqlite",
            store: Arc::new(sqlite),
            _dir: Some(dir),
        },
        Subject {
            name: "fake",
            store: Arc::new(FakeStore::new()),
            _dir: None,
        },
    ]
}

async fn record(store: &Arc<dyn Store>, key: &TargetKey, changes: &[RecordedChange]) {
    for change in changes {
        store.record_change(key, change).await.unwrap();
    }
}

/// `changes(since)` without row ids, after checking the ids rise wherever
/// two rows share a second.
async fn read(store: &Arc<dyn Store>, since: DateTime<Utc>) -> Vec<(TargetKey, RecordedChange)> {
    let rows = store.changes(since).await.unwrap();
    for pair in rows.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert!(
            (a.change.at(), a.id) < (b.change.at(), b.id),
            "rows must be ordered by (at, id): {rows:?}"
        );
    }
    rows.into_iter().map(|r| (r.key, r.change)).collect()
}

#[tokio::test]
async fn a_change_round_trips() {
    for s in subjects() {
        let k = key("shop", "uptime");
        let sub = |n: i64, ms: i64| t(n) + Duration::milliseconds(ms);
        let written = [
            RecordedChange::State {
                from: Up,
                to: Down,
                reason: Some(DownReason::ResponseTimeout),
                at: sub(10, 500),
            },
            RecordedChange::State {
                from: Down,
                to: Degraded,
                reason: None,
                at: sub(15, 1),
            },
            RecordedChange::FaultOpened {
                reason: "probe runner unavailable".into(),
                at: sub(20, 250),
            },
            RecordedChange::FaultResolved { at: sub(30, 999) },
        ];
        record(&s.store, &k, &written).await;

        let expected = vec![
            (
                k.clone(),
                RecordedChange::State {
                    from: Up,
                    to: Down,
                    reason: Some(DownReason::ResponseTimeout),
                    at: t(10),
                },
            ),
            (
                k.clone(),
                RecordedChange::State {
                    from: Down,
                    to: Degraded,
                    reason: None,
                    at: t(15),
                },
            ),
            (
                k.clone(),
                RecordedChange::FaultOpened {
                    reason: "probe runner unavailable".into(),
                    at: t(20),
                },
            ),
            (k.clone(), RecordedChange::FaultResolved { at: t(30) }),
        ];
        assert_eq!(read(&s.store, t(0)).await, expected, "{}", s.name);
    }
}

#[tokio::test]
async fn changes_returns_rows_since_oldest_first() {
    for s in subjects() {
        let k = key("shop", "uptime");
        // Inserted out of time order: the read orders by `at`, not by id.
        record(
            &s.store,
            &k,
            &[state(Unknown, Up, 10), state(Degraded, Up, 30)],
        )
        .await;
        record(&s.store, &k, &[state(Up, Degraded, 20)]).await;

        assert_eq!(
            read(&s.store, t(15)).await,
            vec![
                (k.clone(), state(Up, Degraded, 20)),
                (k.clone(), state(Degraded, Up, 30)),
            ],
            "{}",
            s.name
        );
    }
}

#[tokio::test]
async fn same_second_changes_keep_insertion_order() {
    for s in subjects() {
        let a = key("shop", "uptime");
        let b = key("blog", "uptime");
        record(&s.store, &a, &[state(Up, Down, 10), opened(10)]).await;
        record(&s.store, &b, &[opened(10), state(Up, Down, 10)]).await;

        assert_eq!(
            read(&s.store, t(10)).await,
            vec![
                (a.clone(), state(Up, Down, 10)),
                (a.clone(), opened(10)),
                (b.clone(), opened(10)),
                (b.clone(), state(Up, Down, 10)),
            ],
            "{}",
            s.name
        );
    }
}

#[tokio::test]
async fn an_incident_open_at_since_is_read_back_to_its_opening() {
    for s in subjects() {
        let open = key("shop", "uptime");
        record(
            &s.store,
            &open,
            &[
                state(Unknown, Up, 5),
                state(Up, Down, 10),
                state(Down, Degraded, 20),
                state(Degraded, Down, 40),
            ],
        )
        .await;
        let closed = key("blog", "uptime");
        record(
            &s.store,
            &closed,
            &[state(Up, Down, 10), state(Down, Up, 20)],
        )
        .await;

        assert_eq!(
            read(&s.store, t(30)).await,
            vec![
                (open.clone(), state(Up, Down, 10)),
                (open.clone(), state(Down, Degraded, 20)),
                (open.clone(), state(Degraded, Down, 40)),
            ],
            "{}: the open incident comes back from its opening, the closed one not at all",
            s.name
        );
    }
}

#[tokio::test]
async fn a_fault_open_at_since_is_read_back_to_its_opening() {
    for s in subjects() {
        let open = key("shop", "uptime");
        record(&s.store, &open, &[opened(2), resolved(4), opened(10)]).await;
        let closed = key("blog", "uptime");
        record(&s.store, &closed, &[opened(10), resolved(20)]).await;

        assert_eq!(
            read(&s.store, t(30)).await,
            vec![(open.clone(), opened(10))],
            "{}: only the open fault's opening comes back",
            s.name
        );
    }
}

#[tokio::test]
async fn keys_do_not_leak_into_each_other() {
    for s in subjects() {
        let a = key("shop", "uptime");
        record(&s.store, &a, &[state(Up, Down, 10)]).await;
        // Same target, another metric: closed incident and closed fault.
        let b = key("shop", "tls");
        record(
            &s.store,
            &b,
            &[
                opened(3),
                state(Up, Down, 5),
                resolved(6),
                state(Down, Up, 8),
            ],
        )
        .await;
        // Another target, same metric: closed incident.
        let c = key("blog", "uptime");
        record(
            &s.store,
            &c,
            &[state(Up, Degraded, 4), state(Degraded, Up, 7)],
        )
        .await;

        assert_eq!(
            read(&s.store, t(30)).await,
            vec![(a.clone(), state(Up, Down, 10))],
            "{}",
            s.name
        );
    }
}
