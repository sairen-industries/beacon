//! Old rows are pruned so five metrics per target cannot grow without bound.
//!
//! `Store::prune` itself (cascade-delete, the `PRAGMA foreign_keys=ON`
//! requirement, and the unrepresentable-window regression) is already
//! covered in `api_never_leaks_credentials.rs`, where it landed as part of
//! Task 4. This test exists separately to pin the specific scenario the
//! `[store] retention` config key and the daemon's hourly prune timer rely
//! on: a 90-day-old row is removed, a fresh row survives, and the cascade
//! takes its sample with it.
//!
//! State changes (row 4.12) age out the same way, except the rows the home
//! page still needs: an incident or BEACON fault open at the cutoff keeps
//! its rows back to its opening, so it never loses its real start. Those
//! scenarios run against `SqliteStore` and `FakeStore`, so the fake keeps
//! the same rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, RecordedChange, TargetId, TargetKey,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use tempfile::TempDir;

use HealthState::{Degraded, Down, Up};

/// The retention window every state-change scenario prunes with.
const KEEP: Duration = Duration::from_secs(90 * 86_400);

#[tokio::test]
async fn prune_removes_rows_older_than_retention_and_keeps_newer_ones() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();
    let key = TargetKey::new(TargetId("t".into()), "web-vitals", "uptime");

    let old = ProbeResult {
        key: key.clone(),
        at: Utc::now() - ChronoDuration::days(120),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(10)),
        samples: vec![("latency_ms".into(), 10.0)],
    };
    let recent = ProbeResult {
        at: Utc::now(),
        ..old.clone()
    };
    store.record(&old).await.unwrap();
    store.record(&recent).await.unwrap();

    let removed = store.prune(Duration::from_secs(90 * 86_400)).await.unwrap();
    assert_eq!(removed, 1, "exactly the 120-day-old row should go");

    let history = store.history(&key, 10, None).await.unwrap();
    assert_eq!(history.len(), 1, "the recent row must survive");

    // The cascade must have taken the orphaned sample with it.
    assert_eq!(history[0].samples.len(), 1);
}

/// `n` days before now, in whole seconds as the store keeps it. Days, not
/// seconds, so no scenario sits near the cutoff's second boundary.
fn days_ago(n: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(Utc::now().timestamp() - n * 86_400, 0)
        .unwrap()
}

fn state(from: HealthState, to: HealthState, at: DateTime<Utc>) -> RecordedChange {
    let reason = (to == Down).then_some(DownReason::ConnectRefused);
    RecordedChange::State {
        from,
        to,
        reason,
        at,
    }
}

/// One store under test; `_dir` keeps a SQLite file alive.
struct Subject {
    name: &'static str,
    store: Arc<dyn Store>,
    _dir: Option<TempDir>,
}

fn subjects() -> Vec<Subject> {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("prune.db")).unwrap();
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

fn shop() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "p", "uptime")
}

/// Every stored change, oldest first: nothing is older than 1000 days, so
/// `changes` returns every row still stored.
async fn stored(store: &Arc<dyn Store>) -> Vec<RecordedChange> {
    let rows = store.changes(days_ago(1000)).await.unwrap();
    rows.into_iter().map(|r| r.change).collect()
}

#[tokio::test]
async fn old_changes_are_pruned() {
    for s in subjects() {
        let recent = state(Up, Down, days_ago(1));
        for change in [
            state(Up, Down, days_ago(101)),
            state(Down, Up, days_ago(100)),
            recent.clone(),
        ] {
            s.store.record_change(&shop(), &change).await.unwrap();
        }

        let removed = s.store.prune(KEEP).await.unwrap();

        assert_eq!(
            stored(&s.store).await,
            vec![recent],
            "{}: the closed incident 100 days ago must go, the 1-day-old change stay",
            s.name
        );
        assert_eq!(removed, 2, "{}: the count includes pruned changes", s.name);
    }
}

// Positive control: passes against the prune that ignores `state_changes`,
// and pins that the pruning `old_changes_are_pruned` asks for spares an
// incident still open at the cutoff.
#[tokio::test]
async fn an_open_incidents_rows_survive_prune() {
    for s in subjects() {
        // Opened 120 days ago, eased to Degraded and fell back to Down, never
        // recovered: every row from the opening is still needed.
        let incident = vec![
            state(Up, Down, days_ago(120)),
            state(Down, Degraded, days_ago(110)),
            state(Degraded, Down, days_ago(100)),
        ];
        for change in &incident {
            s.store.record_change(&shop(), change).await.unwrap();
        }

        let removed = s.store.prune(KEEP).await.unwrap();

        let rows = s.store.changes(days_ago(1)).await.unwrap();
        let rows: Vec<RecordedChange> = rows.into_iter().map(|r| r.change).collect();
        assert_eq!(
            rows, incident,
            "{}: an incident open 120 days must keep its rows back to its opening",
            s.name
        );
        assert_eq!(removed, 0, "{}: nothing was pruned", s.name);
    }
}

// Positive control, as above, for an unresolved BEACON fault.
#[tokio::test]
async fn an_open_faults_opening_survives_prune() {
    for s in subjects() {
        let opening = RecordedChange::FaultOpened {
            reason: "probe runner unavailable".into(),
            at: days_ago(120),
        };
        s.store.record_change(&shop(), &opening).await.unwrap();

        let removed = s.store.prune(KEEP).await.unwrap();

        let rows = s.store.changes(days_ago(1)).await.unwrap();
        let rows: Vec<RecordedChange> = rows.into_iter().map(|r| r.change).collect();
        assert_eq!(
            rows,
            vec![opening],
            "{}: a fault open 120 days must keep its opening row",
            s.name
        );
        assert_eq!(removed, 0, "{}: nothing was pruned", s.name);
    }
}

fn probe_at(at: DateTime<Utc>) -> ProbeResult {
    ProbeResult {
        key: shop(),
        at,
        outcome: Outcome::Up { status: 200 },
        latency: None,
        samples: vec![],
    }
}

/// The oldest kept probe says where the prune actually cut, which
/// `/api/reports` needs once `[store] retention` has been raised: the
/// setting says 365 days while everything older than 90 is already gone.
#[tokio::test]
async fn the_oldest_kept_probe_marks_where_the_prune_cut() {
    for s in subjects() {
        assert_eq!(
            s.store.oldest_kept_probe().await.unwrap(),
            None,
            "{}: an empty store has no kept probe",
            s.name
        );
        for at in [days_ago(120), days_ago(60), days_ago(1)] {
            s.store.record(&probe_at(at)).await.unwrap();
        }
        assert_eq!(
            s.store.oldest_kept_probe().await.unwrap(),
            Some(days_ago(120)),
            "{}: before any prune the first probe is kept",
            s.name
        );

        s.store.prune(KEEP).await.unwrap();

        assert_eq!(
            s.store.oldest_kept_probe().await.unwrap(),
            Some(days_ago(60)),
            "{}: after a 90-day prune the oldest kept probe is 60 days old",
            s.name
        );
    }
}
