//! Alerting carries on while the database cannot be written or read.
//!
//! Rationale: every probe starts from the stored state and ends by saving
//! it. When the save fails (a full disk, a read-only volume) the next probe
//! loaded the old row again, so a threshold never counted past one and no
//! Down alert was ever sent; or, with the stored count one short of the
//! threshold, every probe was a fresh change and alerted again. A row that
//! could not be read skipped every probe's verdict. `SqliteStore` now holds
//! each check's newest state in memory, and these tests drive the real
//! scheduler over a real store whose writer refuses writes
//! (`PRAGMA query_only`), as a read-only filesystem does.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, RecordingNotifier, ScriptedMetric};
use chrono::SubsecRound;
use tokio_util::sync::CancellationToken;

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

/// A `since` that `to_utc` refuses, so `load_state` fails on the row.
const UNREADABLE_SINCE: i64 = i64::MAX;

/// One check over a real `SqliteStore`, probed by hand with `probe_once`.
struct Rig {
    _dir: tempfile::TempDir,
    path: PathBuf,
    sqlite: Arc<SqliteStore>,
    store: Arc<dyn Store>,
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    notifier: Arc<RecordingNotifier>,
    notifiers: Vec<Arc<dyn Notifier>>,
}

impl Rig {
    /// A rig whose metric returns `script` in order (thresholds 3 and 2).
    fn new(script: Vec<Outcome>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("beacon.db");
        let sqlite = Arc::new(SqliteStore::open(&path).unwrap());
        let store: Arc<dyn Store> = sqlite.clone();
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(script));
        let notifier = Arc::new(RecordingNotifier::new());
        let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
        Self {
            _dir: dir,
            path,
            sqlite,
            store,
            target,
            key,
            metric,
            notifier,
            notifiers,
        }
    }

    async fn probe(&self, n: usize) {
        for _ in 0..n {
            probe_once(
                &self.key,
                &self.target,
                &self.metric,
                &self.store,
                &self.notifiers,
                None,
                None,
            )
            .await;
        }
    }

    /// The `to` of every alert sent so far, in order.
    fn alerts(&self) -> Vec<HealthState> {
        self.notifier
            .sent()
            .iter()
            .map(|e| e.state_change().expect("a state change").to)
            .collect()
    }

    fn row(&self) -> Row {
        row(&self.path)
    }

    fn corrupt_since(&self) {
        corrupt_since(&self.path);
    }
}

/// The stored `target_state` row, read through a second connection: what a
/// restart would find.
#[derive(Debug, PartialEq)]
struct Row {
    state: String,
    since: i64,
    consecutive_failures: i64,
    last_alert_at: Option<i64>,
}

fn row(path: &Path) -> Row {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row(
        "SELECT state, since, consecutive_failures, last_alert_at FROM target_state",
        [],
        |r| {
            Ok(Row {
                state: r.get(0)?,
                since: r.get(1)?,
                consecutive_failures: r.get(2)?,
                last_alert_at: r.get(3)?,
            })
        },
    )
    .unwrap()
}

fn corrupt_since(path: &Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        "UPDATE target_state SET since = ?1",
        rusqlite::params![UNREADABLE_SINCE],
    )
    .unwrap();
}

/// One Up probe; read-only; five Down probes.
async fn an_outage_starts_while_read_only() -> Rig {
    let mut script = vec![up()];
    script.extend(std::iter::repeat_n(down(), 5));
    let rig = Rig::new(script);
    rig.probe(1).await;
    rig.sqlite.make_writer_read_only_for_test().await;
    rig.probe(5).await;
    rig
}

#[tokio::test]
async fn an_outage_that_starts_while_the_store_cannot_write_alerts_once() {
    let rig = an_outage_starts_while_read_only().await;

    assert_eq!(
        rig.alerts(),
        vec![HealthState::Down],
        "five failing probes through an unwritable store must alert exactly once"
    );
}

#[tokio::test]
async fn a_count_one_short_of_the_threshold_does_not_alert_on_every_probe() {
    let rig = Rig::new(vec![up(), down()]);
    rig.probe(3).await;
    rig.sqlite.make_writer_read_only_for_test().await;
    rig.probe(4).await;

    assert_eq!(
        rig.alerts(),
        vec![HealthState::Down],
        "an outage confirmed through an unwritable store was announced more than once"
    );
}

#[tokio::test]
async fn a_recovery_while_the_store_cannot_write_is_announced_once() {
    let mut script = vec![up(), down(), down(), down()];
    script.extend(std::iter::repeat_n(up(), 4));
    let rig = Rig::new(script);
    rig.probe(4).await;
    assert_eq!(rig.alerts(), vec![HealthState::Down], "the outage alerts");

    rig.sqlite.make_writer_read_only_for_test().await;
    rig.probe(4).await;

    assert_eq!(
        rig.alerts(),
        vec![HealthState::Down, HealthState::Up],
        "a recovery through an unwritable store must be announced once"
    );
}

#[tokio::test]
async fn the_database_is_brought_up_to_date_by_the_next_save() {
    let rig = an_outage_starts_while_read_only().await;
    assert_eq!(rig.row().state, "up", "the row a restart would find");

    rig.sqlite.make_writer_writable_for_test().await;
    rig.probe(1).await;

    let row = rig.row();
    assert_eq!(
        row.state, "down",
        "the next save did not bring the row up to date"
    );
    assert!(
        row.last_alert_at.is_some(),
        "the announced outage's alert time was not saved: {row:?}"
    );
    assert_eq!(rig.alerts(), vec![HealthState::Down], "no second alert");
}

#[tokio::test]
async fn a_store_that_flaps_ends_with_the_newest_state() {
    let rig = Rig::new(vec![up(), down()]);
    rig.probe(2).await;
    rig.sqlite.make_writer_read_only_for_test().await;
    rig.probe(2).await;
    rig.sqlite.make_writer_writable_for_test().await;
    rig.probe(1).await;

    assert_eq!(rig.alerts(), vec![HealthState::Down], "one alert in all");
    let row = rig.row();
    assert_eq!(row.state, "down", "{row:?}");
    assert_eq!(row.consecutive_failures, 4, "{row:?}");
}

#[tokio::test]
async fn a_row_that_cannot_be_read_carries_on_from_memory() {
    let rig = Rig::new(vec![up(), down()]);
    rig.probe(3).await;
    rig.corrupt_since();
    assert_eq!(rig.row().since, UNREADABLE_SINCE);
    rig.probe(4).await;

    assert_eq!(
        rig.alerts(),
        vec![HealthState::Down],
        "an unreadable row froze the count"
    );
    let state = rig
        .store
        .load_state(&rig.key)
        .await
        .expect("the save rewrote the row");
    assert_eq!(state.state, HealthState::Down);
}

#[tokio::test]
async fn a_failed_load_with_nothing_held_leaves_the_row_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    {
        let rig_store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![up(), down()]));
        let notifier = Arc::new(RecordingNotifier::new());
        let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
        for _ in 0..4 {
            probe_once(&key, &target, &metric, &rig_store, &notifiers, None, None).await;
        }
        assert_eq!(notifier.sent().len(), 1, "the seeded outage was announced");
    }
    corrupt_since(&path);
    let before = row(&path);
    assert_eq!(before.state, "down");
    assert!(before.last_alert_at.is_some());

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let target = sample_target();
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![down()]));
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    for _ in 0..2 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    assert!(
        notifier.sent().is_empty(),
        "a check with nothing held must not invent a state and alert"
    );
    assert_eq!(row(&path), before, "the unreadable row was overwritten");
}

/// A cancelled target (a dashboard edit) drops `probe_once` wherever it
/// is waiting, including inside `save_state`'s write. The newest state the
/// scheduler computed must still be what the next probe starts from.
#[tokio::test]
async fn a_save_cut_off_mid_write_leaves_the_newest_state_pending() {
    let rig = Rig::new(vec![up()]);
    rig.probe(1).await;
    let old = rig.store.load_state(&rig.key).await.unwrap();
    rig.sqlite.make_writer_read_only_for_test().await;

    let mut new = old.clone();
    new.state = HealthState::Down;
    new.consecutive_failures = 3;
    let save = rig.store.save_state(&rig.key, &new);
    let finished = tokio::select! {
        biased;
        _ = save => true,
        () = std::future::ready(()) => false,
    };
    assert!(
        !finished,
        "the save finished on its first poll, so it was never cut off"
    );

    assert_eq!(
        rig.store.load_state(&rig.key).await.unwrap(),
        new,
        "a save cut off mid-write left the held copy one state behind"
    );
}

#[tokio::test]
async fn a_writable_store_answers_from_its_row() {
    // The lead's ruling C: with a healthy store nothing changes. A row
    // written behind the store's back is what `load_state` returns, both
    // before any save failed and after a failed save was made good.
    let rig = Rig::new(vec![up()]);
    rig.probe(2).await;
    let conn = rusqlite::Connection::open(&rig.path).unwrap();
    let behind = "UPDATE target_state SET state = 'down', consecutive_failures = 7";
    conn.execute(behind, []).unwrap();

    let state = rig.store.load_state(&rig.key).await.unwrap();
    assert_eq!(
        (state.state, state.consecutive_failures),
        (HealthState::Down, 7),
        "a writable store answered from memory instead of its row"
    );

    rig.sqlite.make_writer_read_only_for_test().await;
    rig.probe(1).await;
    rig.sqlite.make_writer_writable_for_test().await;
    rig.probe(1).await;
    conn.execute(
        "UPDATE target_state SET state = 'up', consecutive_failures = 9",
        [],
    )
    .unwrap();

    let state = rig.store.load_state(&rig.key).await.unwrap();
    assert_eq!(
        (state.state, state.consecutive_failures),
        (HealthState::Up, 9),
        "once a save succeeded again, the row must be what is returned"
    );
}

/// A notifier the test switches between accepting and refusing, which
/// records every attempt.
#[derive(Default)]
struct Switchable {
    refusing: AtomicBool,
    attempts: Mutex<Vec<AlertEvent>>,
}

impl Switchable {
    fn refuse(&self, refusing: bool) {
        self.refusing.store(refusing, Ordering::SeqCst);
    }
    fn attempts(&self) -> Vec<AlertEvent> {
        self.attempts.lock().unwrap().clone()
    }
}

#[async_trait]
impl Notifier for Switchable {
    fn name(&self) -> &str {
        "switchable"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        self.attempts.lock().unwrap().push(event.clone());
        if self.refusing.load(Ordering::SeqCst) {
            return Err(NotifyError::Transport("switchable".into(), "503".into()));
        }
        Ok(())
    }
}

/// The stored row's `owed_recovery_at`, read through a second connection.
fn owed_recovery_at(path: &Path) -> Option<i64> {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row("SELECT owed_recovery_at FROM target_state", [], |r| {
        r.get(0)
    })
    .unwrap()
}

/// A recovery nobody accepted, while the database cannot record that it is
/// owed, is held in memory with the rest of the check's state. It is not
/// sent while the database stays unwritable, even once a notifier accepts:
/// its attempt cannot be recorded, so none is made. Once the database can
/// be written it is sent, once, as the recovery it was.
#[tokio::test]
async fn a_recovery_owed_while_the_store_cannot_write_is_sent_once_it_can() {
    let mut rig = Rig::new(vec![up(), down(), down(), down(), up()]);
    let notifier = Arc::new(Switchable::default());
    rig.notifiers = vec![notifier.clone()];
    let recoveries = |n: &Switchable| {
        n.attempts()
            .into_iter()
            .filter_map(|e| e.state_change().cloned())
            .filter(|c| c.from == HealthState::Down && c.to == HealthState::Up)
            .collect::<Vec<_>>()
    };

    // Down, and announced.
    rig.probe(4).await;
    assert_eq!(notifier.attempts().len(), 1, "the Down alarm");

    // The database cannot be written; the check recovers while the
    // notifier refuses.
    rig.sqlite.make_writer_read_only_for_test().await;
    notifier.refuse(true);
    rig.probe(2).await;
    let refused = recoveries(&notifier);
    assert_eq!(refused.len(), 1, "the recovery was tried once and refused");
    let recovered_at = refused[0].at;
    rig.probe(3).await;
    assert_eq!(
        recoveries(&notifier).len(),
        1,
        "no attempt it cannot record"
    );

    // The notifier accepts, but the database still cannot be written.
    notifier.refuse(false);
    rig.probe(3).await;
    assert_eq!(
        recoveries(&notifier).len(),
        1,
        "sent while its attempt could not be recorded"
    );
    assert_eq!(
        rig.row().state,
        "down",
        "the row a restart would find still shows the outage"
    );

    // The database can be written again: sent on the next due probe.
    rig.sqlite.make_writer_writable_for_test().await;
    let started = Instant::now();
    while recoveries(&notifier).len() < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the held recovery was not sent within 10 s of the database recovering"
        );
        rig.probe(1).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    rig.probe(5).await;

    let sent = recoveries(&notifier);
    assert_eq!(
        sent.len(),
        2,
        "the refused try, then the late one: {sent:?}"
    );
    // The store keeps whole seconds. The late recovery carries the time
    // the target recovered to the whole second when the debt was read back
    // from the row, and with its fraction when it went out on the probe
    // whose save first succeeded, still from the copy held in memory. Which
    // probe that is depends on the back-off, so only the second is compared.
    assert_eq!(
        sent[1].at.trunc_subsecs(0),
        recovered_at.trunc_subsecs(0),
        "the time the target recovered"
    );
    assert_eq!(
        owed_recovery_at(&rig.path),
        None,
        "delivered, so nothing is owed"
    );
    assert_eq!(rig.row().state, "up");
}

/// How often the supervised check probes.
const TICK: Duration = Duration::from_millis(200);

fn always_down() -> MetricFactory {
    Arc::new(|t: &Target| {
        let bad: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![down()]).with_id("bad"));
        Ok(vec![(TargetKey::new(t.id.clone(), "p", "bad"), bad, TICK)])
    })
}

#[tokio::test]
async fn the_supervisor_alerts_once_through_an_unwritable_store() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(&dir.path().join("beacon.db")).unwrap());
    sqlite.make_writer_read_only_for_test().await;
    let store: Arc<dyn Store> = sqlite.clone();
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let cancel = CancellationToken::new();
    let supervisor = Supervisor::new(store, notifiers, always_down(), cancel.clone());

    let mut target = sample_target();
    target.interval = TICK;
    supervisor.apply(vec![target]).await;

    let started = Instant::now();
    while notifier.sent().is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no Down alert within 10 s through an unwritable store"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(TICK * 10).await;
    cancel.cancel();

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "one outage, one alert: {} sent", sent.len());
    assert_eq!(
        sent[0].state_change().expect("a state change").to,
        HealthState::Down
    );
}
