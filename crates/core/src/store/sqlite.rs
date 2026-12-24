//! SQLite-backed store.
//!
//! Rationale: an embedded file database means the customer runs one container,
//! not two. rusqlite is synchronous, so every call is wrapped in
//! `spawn_blocking` rather than run inside the async task — earlier SAIREN code
//! ran blocking work directly on the runtime and merely got away with it.
//!
//! One writer and a pool of readers: SQLite allows one writer at a time, but
//! in WAL mode readers run beside it, so a dashboard read or a probe's state
//! load never queues behind a write. Writes still queue, but only behind
//! other writes. Readers are opened `query_only`, so a write routed to the
//! read path by mistake fails loudly instead of racing the writer. Under WAL
//! a read sees everything committed before it began, and a write returns
//! only after it commits, so a read that starts after a write returns sees
//! it, although the two ran on different connections.
//!
//! `PRAGMA foreign_keys=ON` is set per-connection at open time. SQLite does
//! not enforce foreign keys unless this is set on every connection that
//! touches the database — without it, `probe_samples`' `ON DELETE CASCADE`
//! silently does nothing and pruned probes leave orphaned sample rows behind
//! forever.
//!
//! Each check's newest state is also held in memory (`held::HeldStates`):
//! the state it was last saved with, or first read as, and whether the
//! database has it. `save_state` holds the state as unsaved before its
//! write starts and marks it saved once the write succeeds, so a save that
//! fails, or is dropped mid-write by a cancelled target, leaves the newest
//! state pending. When a save fails (a full disk, a read-only volume),
//! `load_state` answers from the unsaved copy, so thresholds keep counting
//! and a change alerts once instead of never or on every probe; when the
//! row cannot be read, it answers from the held copy if there is one. In
//! every other case it reads the row, exactly as without the map. The store
//! holds it, not the probe loop, because every one of a probe's saves passes
//! through `save_state`, including the alert-sending ones, and the store
//! outlives a reload's respawned probe tasks. The next successful save
//! writes the whole row, which brings the database up to date.
//!
//! A heartbeat check-in the database refused is held in memory too
//! (`held_checkins::HeldCheckIns`), and `checkin` lays it over the row, so
//! a job answered 503 still reads as having checked in and BEACON's own
//! fault never reads as a missed check-in. With nothing held, `checkin`
//! answers exactly the row.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tracing::warn;

use crate::diagnosis::{
    Answer, AnswerRecord, Cause, ChangeAction, ChangeEvent, CoFailure, IncidentRef,
    StoredChangeEvent, Verdict,
};
use crate::domain::{
    DownReason, HealthState, ProbeResult, RecordedChange, Severity, Signal, TargetId, TargetKey,
    TargetState,
};
use crate::episode::{extend_or_open, Episode, EpisodeWrite};
use crate::plugin::Checkpoint;
use crate::store::held::HeldStates;
use crate::store::held_checkins::HeldCheckIns;
use crate::store::{
    migrate, ChangeRow, CheckInKind, CheckInRow, DiagnosisRow, GroupChoice, GroupRow, HistoryRow,
    NewSilence, OutcomeCounts, PingError, SeriesPoint, SignalRow, Silence, StatusRow, Store,
    StoreError, UptimeRow,
};

/// How many reader connections the pool holds.
pub const READERS: usize = 4;

/// Rows of `probe_results`, and of `state_changes`, deleted per prune
/// transaction.
pub const PRUNE_BATCH: usize = 5000;

/// Where the database file lives.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// Filesystem path to the SQLite database file.
    pub path: PathBuf,
}

/// Probe history, per-metric state and advisory signals in a single SQLite file.
pub struct SqliteStore {
    writer: Arc<Mutex<Connection>>,
    readers: Arc<ReaderPool>,
    path: String,
    /// Rows of `probe_results` per prune batch: `PRUNE_BATCH` unless a test
    /// sets it.
    prune_batch: usize,
    /// Called after each committed prune batch; `None` in production.
    prune_hook: PruneHook,
    /// Each check's newest state, and whether the database has it.
    held: HeldStates,
    /// The heartbeat check-ins the database refused.
    held_checkins: HeldCheckIns,
}

/// A callback run after each committed prune batch (tests only set one).
type PruneHook = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// Reader connections, checked out one per read.
///
/// A permit is taken asynchronously before the blocking thread starts, so a
/// read waiting for a connection holds no blocking thread; a held permit
/// guarantees an idle connection.
struct ReaderPool {
    idle: Mutex<Vec<Connection>>,
    permits: Arc<Semaphore>,
}

/// A reader checked out of the pool; it goes back when this drops, whatever
/// the read returned, and even if it panicked.
struct Checkout<'a> {
    pool: &'a ReaderPool,
    conn: Option<Connection>,
}

impl Drop for Checkout<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool
                .idle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(conn);
        }
    }
}

impl SqliteStore {
    /// Open (creating if absent) and bring the schema up to date.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let display = path.display().to_string();
        let open_err = |e: rusqlite::Error| StoreError::Open(display.clone(), e.to_string());

        let writer = Connection::open(path).map_err(open_err)?;
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 PRAGMA foreign_keys=ON;
                 PRAGMA busy_timeout=5000;",
            )
            .map_err(open_err)?;

        // Before any reader opens, so no reader sees a half-migrated schema.
        migrate::apply(&writer)?;

        let mut idle = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let reader = Connection::open(path).map_err(open_err)?;
            reader
                .execute_batch(
                    "PRAGMA synchronous=NORMAL;
                     PRAGMA foreign_keys=ON;
                     PRAGMA busy_timeout=5000;
                     PRAGMA query_only=ON;",
                )
                .map_err(open_err)?;
            idle.push(reader);
        }

        Ok(Self {
            writer: Arc::new(Mutex::new(writer)),
            readers: Arc::new(ReaderPool {
                idle: Mutex::new(idle),
                permits: Arc::new(Semaphore::new(READERS)),
            }),
            path: display,
            prune_batch: PRUNE_BATCH,
            prune_hook: Arc::default(),
            held: HeldStates::new(),
            held_checkins: HeldCheckIns::new(),
        })
    }

    /// Run `f` on a reader connection, on a blocking thread.
    async fn read<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let permit = Arc::clone(&self.readers.permits)
            .acquire_owned()
            .await
            .map_err(|_| StoreError::Open(self.path.clone(), "reader pool closed".into()))?;
        let readers = Arc::clone(&self.readers);
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            // Declared first so it drops last: the connection is back in
            // `idle` before the permit that promises it is released.
            let _permit = permit;
            let conn = readers
                .idle
                .lock()
                .map_err(|_| StoreError::Open(path.clone(), "reader pool mutex poisoned".into()))?
                .pop()
                .ok_or_else(|| StoreError::Open(path.clone(), "reader pool empty".into()))?;
            let checkout = Checkout {
                pool: &readers,
                conn: Some(conn),
            };
            match &checkout.conn {
                Some(conn) => f(conn),
                None => Err(StoreError::Open(path, "reader pool empty".into())),
            }
        })
        .await
        .map_err(|e| StoreError::Open(self.path.clone(), e.to_string()))?
    }

    /// Run `f` on the writer connection, on a blocking thread.
    async fn write<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let writer = Arc::clone(&self.writer);
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .map_err(|_| StoreError::Open(path, "connection mutex poisoned".into()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| StoreError::Open(self.path.clone(), e.to_string()))?
    }

    /// How many results are stored for a target's metric. Used by tests and,
    /// later, the dashboard's history view.
    pub async fn count_results(&self, key: &TargetKey) -> Result<i64, StoreError> {
        let key = key.clone();
        self.read(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM probe_results
                  WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3",
                rusqlite::params![key.target.0, key.plugin, key.metric],
                |row| row.get(0),
            )
            .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))
        })
        .await
    }

    /// How many rows are in `probe_samples`. Exists for tests: proves the
    /// `ON DELETE CASCADE` from `probe_results` actually fires on prune,
    /// rather than merely asserting the parent row is gone.
    pub async fn count_samples(&self) -> Result<i64, StoreError> {
        self.read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM probe_samples", [], |row| row.get(0))
                .map_err(|e| StoreError::Query("probe_samples".into(), e.to_string()))
        })
        .await
    }

    /// Whether every connection this store uses has `PRAGMA foreign_keys` on:
    /// a reader and the writer, since the pragma is per connection.
    ///
    /// Exists for tests: SQLite's default for this pragma varies across
    /// builds, so a cascade-delete test passing is not, by itself, proof that
    /// `open` set the pragma — it could be silently relying on a build
    /// default that a different SQLite would not share. This makes the pragma
    /// itself, not just its downstream effect, directly assertable.
    pub async fn foreign_keys_enabled(&self) -> Result<bool, StoreError> {
        let path = self.path.clone();
        let reader = self.read(move |conn| foreign_keys_on(conn, &path)).await?;
        let path = self.path.clone();
        let writer = self.write(move |conn| foreign_keys_on(conn, &path)).await?;
        Ok(reader && writer)
    }
}

/// Whether `conn` has `PRAGMA foreign_keys` on.
fn foreign_keys_on(conn: &Connection, path: &str) -> Result<bool, StoreError> {
    let enabled: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .map_err(|e| StoreError::Open(path.to_string(), e.to_string()))?;
    Ok(enabled != 0)
}

#[cfg(any(test, feature = "test-util"))]
impl SqliteStore {
    /// Lock the writer until the returned guard drops.
    pub fn hold_writer_for_test(&self) -> WriterHold<'_> {
        WriterHold(self.writer.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Use `n` rows per prune batch (at least one, so the loop always ends).
    pub fn with_prune_batch_for_test(self, n: usize) -> Self {
        Self {
            prune_batch: n.max(1),
            ..self
        }
    }

    /// Call `hook` after each committed batch, with the writer released.
    pub fn on_prune_batch_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.prune_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Whether the writer is free right now (`try_lock` succeeds).
    pub fn writer_is_free_for_test(&self) -> bool {
        self.writer.try_lock().is_ok()
    }

    /// Execute `sql` on a reader connection (to prove readers refuse writes).
    pub async fn execute_on_reader_for_test(&self, sql: &str) -> Result<(), StoreError> {
        let sql = sql.to_string();
        self.read(move |conn| {
            conn.execute_batch(&sql)
                .map_err(|e| StoreError::Query(sql.clone(), e.to_string()))
        })
        .await
    }

    /// The heartbeat row's `at`, or `None` if no ping has written it.
    pub async fn heartbeat_for_test(&self) -> Result<Option<i64>, StoreError> {
        self.read(|conn| {
            conn.query_row("SELECT at FROM heartbeat WHERE id = 1", [], |r| r.get(0))
                .optional()
                .map_err(|e| StoreError::Query("heartbeat".into(), e.to_string()))
        })
        .await
    }

    /// Set `PRAGMA query_only=ON` on the writer, so every write fails as it
    /// would on a read-only filesystem.
    pub async fn make_writer_read_only_for_test(&self) {
        let path = self.path.clone();
        let set = self
            .write(move |conn| {
                conn.pragma_update(None, "query_only", true)
                    .map_err(|e| StoreError::Open(path, e.to_string()))
            })
            .await;
        if let Err(e) = set {
            panic!("could not make the writer read-only: {e}");
        }
    }

    /// Undo `make_writer_read_only_for_test`.
    pub async fn make_writer_writable_for_test(&self) {
        let path = self.path.clone();
        let set = self
            .write(move |conn| {
                conn.pragma_update(None, "query_only", false)
                    .map_err(|e| StoreError::Open(path, e.to_string()))
            })
            .await;
        if let Err(e) = set {
            panic!("could not make the writer writable: {e}");
        }
    }
}

/// The writer, locked for as long as this lives.
#[cfg(any(test, feature = "test-util"))]
pub struct WriterHold<'a>(
    #[expect(dead_code, reason = "held only for its drop, which unlocks the writer")]
    std::sync::MutexGuard<'a, Connection>,
);

#[async_trait]
impl Store for SqliteStore {
    async fn record(&self, result: &ProbeResult) -> Result<i64, StoreError> {
        let key = result.key.clone();
        let at = result.at.timestamp();
        let outcome = result.outcome.tag().to_string();
        let status = match &result.outcome {
            crate::domain::Outcome::Up { status }
            | crate::domain::Outcome::Degraded { status, .. } => Some(i64::from(*status)),
            crate::domain::Outcome::Down { .. } => None,
            crate::domain::Outcome::Unmeasured { .. } => None,
            crate::domain::Outcome::Skipped { .. } => None,
        };
        let reason = match &result.outcome {
            crate::domain::Outcome::Down { reason } => {
                Some(serde_json::to_string(reason).unwrap_or_else(|_| reason.to_string()))
            }
            crate::domain::Outcome::Unmeasured { reason } => Some(reason.clone()),
            crate::domain::Outcome::Skipped { reason } => Some(reason.clone()),
            crate::domain::Outcome::Degraded { reason, .. } => reason.clone(),
            crate::domain::Outcome::Up { .. } => None,
        };
        let latency_ms = result.latency.map(|d| d.as_millis() as i64);
        let samples = result.samples.clone();

        self.write(move |conn| {
            let tx = conn
                .transaction()
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            tx.execute(
                "INSERT INTO probe_results
                    (target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    key.target.0,
                    key.plugin,
                    key.metric,
                    at,
                    outcome,
                    status,
                    reason,
                    latency_ms
                ],
            )
            .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            let probe_id = tx.last_insert_rowid();

            for (name, value) in &samples {
                tx.execute(
                    "INSERT INTO probe_samples (probe_id, name, value) VALUES (?1, ?2, ?3)",
                    rusqlite::params![probe_id, name, value],
                )
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;
            }

            tx.commit()
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            Ok(probe_id)
        })
        .await
    }

    async fn load_state(&self, key: &TargetKey) -> Result<TargetState, StoreError> {
        if let Some(state) = self.held.pending(key) {
            return Ok(state);
        }
        let held_key = key.clone();
        let key = key.clone();

        let read = self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT state, since, consecutive_failures, consecutive_successes,
                            consecutive_latency_samples, last_alert_at, last_alarm_attempt_at,
                            consecutive_unmeasured, fault_since, last_fault_alert_at,
                            last_fault_attempt_at, streak_since, outage_since,
                            last_reminder_at, last_reminder_attempt_at,
                            owed_recovery_at, owed_recovery_down_since,
                            owed_recovery_ended_at, owed_recovery_attempt_at
                     FROM target_state
                     WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3",
                    rusqlite::params![key.target.0, key.plugin, key.metric],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, Option<i64>>(5)?,
                            row.get::<_, Option<i64>>(6)?,
                            row.get::<_, i64>(7)?,
                            row.get::<_, Option<i64>>(8)?,
                            row.get::<_, Option<i64>>(9)?,
                            row.get::<_, Option<i64>>(10)?,
                            row.get::<_, Option<i64>>(11)?,
                            row.get::<_, Option<i64>>(12)?,
                            row.get::<_, Option<i64>>(13)?,
                            row.get::<_, Option<i64>>(14)?,
                            row.get::<_, Option<i64>>(15)?,
                            row.get::<_, Option<i64>>(16)?,
                            row.get::<_, Option<i64>>(17)?,
                            row.get::<_, Option<i64>>(18)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            let Some((
                state,
                since,
                failures,
                successes,
                latency_samples,
                last_alert,
                last_attempt,
                unmeasured,
                fault_since,
                last_fault_alert,
                last_fault_attempt,
                streak_since,
                outage_since,
                last_reminder,
                last_reminder_attempt,
                owed_at,
                owed_down_since,
                owed_ended_at,
                owed_attempt_at,
            )) = row
            else {
                return Ok(TargetState::unknown(Utc::now()));
            };

            let state = HealthState::from_tag(&state).ok_or_else(|| {
                StoreError::Corrupt(key.to_string(), format!("unknown state tag {state}"))
            })?;

            Ok(TargetState {
                state,
                since: to_utc(since, &key)?,
                consecutive_failures: failures as u32,
                consecutive_successes: successes as u32,
                consecutive_latency_samples: latency_samples as u32,
                last_alert_at: last_alert.map(|t| to_utc(t, &key)).transpose()?,
                last_alarm_attempt_at: last_attempt.map(|t| to_utc(t, &key)).transpose()?,
                consecutive_unmeasured: unmeasured as u32,
                fault_since: fault_since.map(|t| to_utc(t, &key)).transpose()?,
                last_fault_alert_at: last_fault_alert.map(|t| to_utc(t, &key)).transpose()?,
                last_fault_attempt_at: last_fault_attempt.map(|t| to_utc(t, &key)).transpose()?,
                streak_since: streak_since.map(|t| to_utc(t, &key)).transpose()?,
                outage_since: outage_since.map(|t| to_utc(t, &key)).transpose()?,
                last_reminder_at: last_reminder.map(|t| to_utc(t, &key)).transpose()?,
                last_reminder_attempt_at: last_reminder_attempt
                    .map(|t| to_utc(t, &key))
                    .transpose()?,
                owed_recovery: owed_recovery(
                    owed_at,
                    owed_down_since,
                    owed_ended_at,
                    owed_attempt_at,
                ),
            })
        });
        match read.await {
            Ok(state) => {
                self.held.read(&held_key, &state);
                Ok(state)
            }
            Err(e) => match self.held.newest(&held_key) {
                Some(state) => {
                    warn!(
                        key = %held_key,
                        error = %e,
                        "could not read this check's state; carrying on from the state held in memory"
                    );
                    Ok(state)
                }
                None => Err(e),
            },
        }
    }

    async fn save_state(&self, key: &TargetKey, state: &TargetState) -> Result<(), StoreError> {
        // Held before the write starts: a save dropped mid-write (a
        // cancelled target) leaves the newest state pending.
        self.held.unsaved(key, state);
        let held_key = key.clone();
        let held_state = state.clone();
        let key = key.clone();
        let state = state.clone();

        let write = self.write(move |conn| {
            conn.execute(
                "INSERT INTO target_state
                        (target_id, plugin_id, metric_id, state, since, consecutive_failures,
                         consecutive_successes, consecutive_latency_samples, last_alert_at,
                         last_alarm_attempt_at, consecutive_unmeasured, fault_since,
                         last_fault_alert_at, last_fault_attempt_at, streak_since, outage_since,
                         last_reminder_at, last_reminder_attempt_at, owed_recovery_at,
                         owed_recovery_down_since, owed_recovery_ended_at,
                         owed_recovery_attempt_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                             ?17, ?18, ?19, ?20, ?21, ?22)
                     ON CONFLICT(target_id, plugin_id, metric_id) DO UPDATE SET
                        state = excluded.state,
                        since = excluded.since,
                        consecutive_failures = excluded.consecutive_failures,
                        consecutive_successes = excluded.consecutive_successes,
                        consecutive_latency_samples = excluded.consecutive_latency_samples,
                        last_alert_at = excluded.last_alert_at,
                        last_alarm_attempt_at = excluded.last_alarm_attempt_at,
                        consecutive_unmeasured = excluded.consecutive_unmeasured,
                        fault_since = excluded.fault_since,
                        last_fault_alert_at = excluded.last_fault_alert_at,
                        last_fault_attempt_at = excluded.last_fault_attempt_at,
                        streak_since = excluded.streak_since,
                        outage_since = excluded.outage_since,
                        last_reminder_at = excluded.last_reminder_at,
                        last_reminder_attempt_at = excluded.last_reminder_attempt_at,
                        owed_recovery_at = excluded.owed_recovery_at,
                        owed_recovery_down_since = excluded.owed_recovery_down_since,
                        owed_recovery_ended_at = excluded.owed_recovery_ended_at,
                        owed_recovery_attempt_at = excluded.owed_recovery_attempt_at",
                rusqlite::params![
                    key.target.0,
                    key.plugin,
                    key.metric,
                    state.state.tag(),
                    state.since.timestamp(),
                    i64::from(state.consecutive_failures),
                    i64::from(state.consecutive_successes),
                    i64::from(state.consecutive_latency_samples),
                    state.last_alert_at.map(|t| t.timestamp()),
                    state.last_alarm_attempt_at.map(|t| t.timestamp()),
                    i64::from(state.consecutive_unmeasured),
                    state.fault_since.map(|t| t.timestamp()),
                    state.last_fault_alert_at.map(|t| t.timestamp()),
                    state.last_fault_attempt_at.map(|t| t.timestamp()),
                    state.streak_since.map(|t| t.timestamp()),
                    state.outage_since.map(|t| t.timestamp()),
                    state.last_reminder_at.map(|t| t.timestamp()),
                    state.last_reminder_attempt_at.map(|t| t.timestamp()),
                    state.owed_recovery.map(|o| o.at.timestamp()),
                    state.owed_recovery.map(|o| o.down_since.timestamp()),
                    state.owed_recovery.map(|o| o.ended_at.timestamp()),
                    state.owed_recovery.map(|o| o.last_attempt_at.timestamp()),
                ],
            )
            .map(|_| ())
            .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))
        });
        let saved = write.await;
        if saved.is_ok() {
            self.held.saved(&held_key, &held_state);
        }
        saved
    }

    async fn status(&self) -> Result<Vec<StatusRow>, StoreError> {
        let path = self.path.clone();

        self.read(move |conn| {
            // One statement: each key's latest probe is found by a correlated
            // subquery (a single seek on probe_results(target_id, plugin_id,
            // metric_id, at DESC)), then joined to that probe and its samples.
            // A key with several samples comes back as several consecutive
            // rows, folded below; a key never probed comes back once with
            // NULL probe columns, thanks to the LEFT JOINs.
            let mut stmt = conn
                .prepare(
                    "WITH latest AS (
                       SELECT s.target_id, s.plugin_id, s.metric_id, s.state, s.since,
                              s.fault_since, s.outage_since,
                              (SELECT p.id FROM probe_results p
                                WHERE p.target_id = s.target_id AND p.plugin_id = s.plugin_id
                                  AND p.metric_id = s.metric_id
                                ORDER BY p.at DESC, p.id DESC LIMIT 1) AS probe_id
                         FROM target_state s
                     )
                     SELECT l.target_id, l.plugin_id, l.metric_id, l.state, l.since,
                            l.fault_since, p.at, p.outcome, p.reason, p.latency_ms,
                            ps.name, ps.value, l.outage_since
                       FROM latest l
                       LEFT JOIN probe_results p  ON p.id = l.probe_id
                       LEFT JOIN probe_samples ps ON ps.probe_id = p.id
                      ORDER BY l.target_id, l.plugin_id, l.metric_id, ps.name",
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            // A row that cannot be read is a problem with that key's data,
            // not with opening the database, so it is a query error naming
            // the key once the key columns have been read.
            let mut rows = stmt
                .query([])
                .map_err(|e| StoreError::Query("status".into(), e.to_string()))?;

            let mut out: Vec<StatusRow> = Vec::new();
            while let Some(row) = rows
                .next()
                .map_err(|e| StoreError::Query("status".into(), e.to_string()))?
            {
                let status_err =
                    |e: rusqlite::Error| StoreError::Query("status".into(), e.to_string());
                let key = TargetKey::new(
                    TargetId(row.get(0).map_err(status_err)?),
                    row.get::<_, String>(1).map_err(status_err)?,
                    row.get::<_, String>(2).map_err(status_err)?,
                );
                let query = |e: rusqlite::Error| StoreError::Query(key.to_string(), e.to_string());
                let name: Option<String> = row.get(10).map_err(query)?;
                let value: Option<f64> = row.get(11).map_err(query)?;
                let sample = name.zip(value);

                // Rows are ordered by key, so a row for the key just started
                // only adds a sample to it.
                if let Some(last) = out.last_mut() {
                    if last.target_id == key.target
                        && last.plugin_id == key.plugin
                        && last.metric_id == key.metric
                    {
                        last.last_samples.extend(sample);
                        continue;
                    }
                }

                let state: String = row.get(3).map_err(query)?;
                let since: i64 = row.get(4).map_err(query)?;
                let fault_since: Option<i64> = row.get(5).map_err(query)?;
                let at: Option<i64> = row.get(6).map_err(query)?;
                let outage_since: Option<i64> = row.get(12).map_err(query)?;
                let state = HealthState::from_tag(&state).ok_or_else(|| {
                    StoreError::Corrupt(key.to_string(), format!("unknown state tag {state}"))
                })?;
                out.push(StatusRow {
                    since: to_utc(since, &key)?,
                    last_probe_at: at.map(|t| to_utc(t, &key)).transpose()?,
                    last_outcome: row.get(7).map_err(query)?,
                    last_latency_ms: row.get(9).map_err(query)?,
                    last_samples: sample.into_iter().collect(),
                    last_reason: row.get(8).map_err(query)?,
                    fault_since: fault_since.map(|t| to_utc(t, &key)).transpose()?,
                    outage_since: outage_since.map(|t| to_utc(t, &key)).transpose()?,
                    state,
                    target_id: key.target,
                    plugin_id: key.plugin,
                    metric_id: key.metric,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn history(
        &self,
        key: &TargetKey,
        limit: i64,
        before: Option<DateTime<Utc>>,
    ) -> Result<Vec<HistoryRow>, StoreError> {
        let key = key.clone();
        // `at` is whole seconds, so a fractional cursor rounds UP: every
        // stored second strictly below 12:00:30.5 is also below 12:00:31.
        // Flooring to 12:00:30 would drop the row at 12:00:30, which is
        // older than the cursor.
        let cutoff = before.map_or(i64::MAX, |t| {
            t.timestamp() + i64::from(t.timestamp_subsec_nanos() > 0)
        });
        let limit = limit.clamp(1, 1000);

        self.read(move |conn| {
            // One statement: the page of probes is chosen first, so LIMIT
            // counts probes rather than probe-sample rows, then joined to
            // its samples. A probe with several samples comes back as
            // several consecutive rows, folded below.
            let mut stmt = conn
                .prepare(
                    "SELECT p.id, p.at, p.outcome, p.status, p.reason, p.latency_ms,
                            ps.name, ps.value
                       FROM (SELECT id, at, outcome, status, reason, latency_ms
                               FROM probe_results
                              WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                                AND at < ?4
                              ORDER BY at DESC, id DESC
                              LIMIT ?5) p
                       LEFT JOIN probe_samples ps ON ps.probe_id = p.id
                      -- `at` is whole seconds; same-second rows tie-break on
                      -- `id DESC` so \"newest first\" still holds within a
                      -- second, not just across seconds.
                      ORDER BY p.at DESC, p.id DESC, ps.name",
                )
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            let rows = stmt
                .query_map(
                    rusqlite::params![key.target.0, key.plugin, key.metric, cutoff, limit],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<i64>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, Option<f64>>(7)?,
                        ))
                    },
                )
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;

            let mut out: Vec<HistoryRow> = Vec::new();
            let mut last_id = None;
            for row in rows {
                let (id, at, outcome, status, reason, latency_ms, name, value) =
                    row.map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;
                let sample = name.zip(value);

                // Rows are ordered by probe, so a row for the probe just
                // started only adds a sample to it.
                if last_id == Some(id) {
                    if let Some(last) = out.last_mut() {
                        last.samples.extend(sample);
                    }
                    continue;
                }
                last_id = Some(id);

                out.push(HistoryRow {
                    at: to_utc(at, &key)?,
                    outcome,
                    status,
                    reason,
                    latency_ms,
                    samples: sample.into_iter().collect(),
                });
            }
            Ok(out)
        })
        .await
    }

    async fn series(
        &self,
        key: &TargetKey,
        sample: &str,
        since: DateTime<Utc>,
        bucket_secs: i64,
    ) -> Result<Vec<SeriesPoint>, StoreError> {
        let key = key.clone();
        let sample = sample.to_string();
        let since = since.timestamp();
        // SQLite's integer division by zero yields NULL, which would fold
        // every reading into one bucket with no time; refuse instead.
        if bucket_secs <= 0 {
            return Err(StoreError::Query(
                key.to_string(),
                format!("bucket width must be positive, got {bucket_secs}"),
            ));
        }

        self.read(move |conn| {
            let query = |e: rusqlite::Error| StoreError::Query(key.to_string(), e.to_string());
            // `/` on integers truncates toward zero, so a negative `at` would
            // land in the bucket above it. BEACON's timestamps are all after
            // the epoch, so every bucket starts at a multiple of the width.
            let mut stmt = conn
                .prepare(
                    "SELECT (r.at / ?5) * ?5 AS bucket, MIN(s.value), AVG(s.value), MAX(s.value),
                            COUNT(*)
                       FROM probe_results r JOIN probe_samples s ON s.probe_id = r.id
                      WHERE r.target_id = ?1 AND r.plugin_id = ?2 AND r.metric_id = ?3
                        AND s.name = ?4 AND r.at >= ?6
                      GROUP BY bucket
                      ORDER BY bucket",
                )
                .map_err(query)?;
            let rows = stmt
                .query_map(
                    rusqlite::params![
                        key.target.0,
                        key.plugin,
                        key.metric,
                        sample,
                        bucket_secs,
                        since
                    ],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, f64>(1)?,
                            row.get::<_, f64>(2)?,
                            row.get::<_, f64>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
                .map_err(query)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query)?;

            rows.into_iter()
                .map(|(bucket, min, avg, max, count)| {
                    Ok(SeriesPoint {
                        at: to_utc(bucket, &key)?,
                        min,
                        avg,
                        max,
                        count: to_count(count, &key)?,
                    })
                })
                .collect()
        })
        .await
    }

    async fn uptime(&self, now: DateTime<Utc>) -> Result<Vec<UptimeRow>, StoreError> {
        let day = (now - chrono::Duration::hours(24)).timestamp();
        let week = (now - chrono::Duration::days(7)).timestamp();
        let month = (now - chrono::Duration::days(30)).timestamp();

        // One key at a time, each its own read: a reader is checked out per
        // key, so on a busy pool other reads wait for at most one key's
        // count, never the whole of it. Each count is a key-prefixed range,
        // so it seeks the key index to the month's rows as `series` does,
        // rather than scanning every key's whole retention. Counts for
        // different keys may be a few milliseconds apart, which uptime
        // percentages cannot show.
        let keys = self
            .read(|conn| {
                stored_keys(conn).map_err(|e| StoreError::Query("uptime".into(), e.to_string()))
            })
            .await?;

        let mut rows = Vec::with_capacity(keys.len());
        for key in keys {
            let row = self
                .read(move |conn| uptime_row(conn, key, [day, week, month]))
                .await?;
            rows.extend(row);
        }
        Ok(rows)
    }

    async fn latest_down_reason(
        &self,
        key: &TargetKey,
    ) -> Result<Option<crate::domain::DownReason>, StoreError> {
        let key = key.clone();

        self.read(move |conn| {
            let stored: Option<Option<String>> = conn
                .query_row(
                    "SELECT reason
                       FROM probe_results
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                        AND outcome = 'down'
                      ORDER BY at DESC, id DESC
                      LIMIT 1",
                    rusqlite::params![key.target.0, key.plugin, key.metric],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;
            match stored.flatten() {
                None => Ok(None),
                Some(text) => serde_json::from_str(&text).map(Some).map_err(|e| {
                    StoreError::Corrupt(key.to_string(), format!("stored down reason: {e}"))
                }),
            }
        })
        .await
    }

    async fn record_change(
        &self,
        key: &TargetKey,
        change: &RecordedChange,
    ) -> Result<(), StoreError> {
        let key = key.clone();
        let at = change.at().timestamp();
        let (kind, from, to, reason) = match change {
            RecordedChange::State {
                from, to, reason, ..
            } => {
                let reason = reason
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;
                ("state", Some(from.tag()), Some(to.tag()), reason)
            }
            RecordedChange::FaultOpened { reason, .. } => {
                ("fault_opened", None, None, Some(reason.clone()))
            }
            RecordedChange::FaultResolved { .. } => ("fault_resolved", None, None, None),
        };

        self.write(move |conn| {
            conn.execute(
                "INSERT INTO state_changes
                    (target_id, plugin_id, metric_id, at, kind, from_state, to_state, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    key.target.0,
                    key.plugin,
                    key.metric,
                    at,
                    kind,
                    from,
                    to,
                    reason
                ],
            )
            .map_err(|e| StoreError::Query(key.to_string(), e.to_string()))?;
            Ok(())
        })
        .await
    }

    async fn changes(&self, since: DateTime<Utc>) -> Result<Vec<ChangeRow>, StoreError> {
        let since = since.timestamp();
        self.read(move |conn| changes_since(conn, since)).await
    }

    async fn key_changes(
        &self,
        key: &TargetKey,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeRow>, StoreError> {
        let key = key.clone();
        let since = since.timestamp();
        self.read(move |conn| {
            let q = |e: rusqlite::Error| StoreError::Query(key.to_string(), e.to_string());
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {CHANGE_COLUMNS} FROM state_changes
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                        AND at >= ?4
                      ORDER BY at, id"
                ))
                .map_err(q)?;
            let raws = stmt
                .query_map(
                    rusqlite::params![key.target.0, key.plugin, key.metric, since],
                    raw_change,
                )
                .map_err(q)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(q)?;
            raws.into_iter().map(decode_change).collect()
        })
        .await
    }

    async fn record_change_events(&self, events: &[ChangeEvent]) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let events = events.to_vec();
        self.write(move |conn| {
            let q = |e: rusqlite::Error| StoreError::Query("change_events".into(), e.to_string());
            let tx = conn.transaction().map_err(q)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT OR IGNORE INTO change_events
                             (at, source, action, actor, summary, link, scope)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )
                    .map_err(q)?;
                for event in &events {
                    stmt.execute(rusqlite::params![
                        event.at.timestamp(),
                        event.source,
                        event.action.tag(),
                        event.actor,
                        event.summary,
                        event.link,
                        event.scope,
                    ])
                    .map_err(q)?;
                }
            }
            tx.commit().map_err(q)
        })
        .await
    }

    async fn change_events_in(
        &self,
        scopes: &[String],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<StoredChangeEvent>, StoreError> {
        if scopes.is_empty() {
            return Ok(Vec::new());
        }
        let scopes = serde_json::to_string(scopes)
            .map_err(|e| StoreError::Query("change_events".into(), e.to_string()))?;
        let (from, to) = (from.timestamp(), to.timestamp());
        self.read(move |conn| {
            let q = |e: rusqlite::Error| StoreError::Query("change_events".into(), e.to_string());
            let mut stmt = conn
                .prepare(
                    "SELECT id, at, source, action, actor, summary, link, scope
                       FROM change_events
                      WHERE scope IN (SELECT value FROM json_each(?1))
                        AND at >= ?2 AND at <= ?3
                      ORDER BY at, id",
                )
                .map_err(q)?;
            let rows = stmt
                .query_map(rusqlite::params![scopes, from, to], change_event_from_row)
                .map_err(q)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(q)?;
            rows.into_iter().collect()
        })
        .await
    }

    async fn change_event(&self, id: i64) -> Result<Option<StoredChangeEvent>, StoreError> {
        self.read(move |conn| {
            let q = |e: rusqlite::Error| StoreError::Query("change_events".into(), e.to_string());
            let mut stmt = conn
                .prepare(
                    "SELECT id, at, source, action, actor, summary, link, scope
                       FROM change_events
                      WHERE id = ?1",
                )
                .map_err(q)?;
            let mut rows = stmt.query_map([id], change_event_from_row).map_err(q)?;
            match rows.next() {
                Some(row) => row.map_err(q)?.map(Some),
                None => Ok(None),
            }
        })
        .await
    }

    async fn target_silences(
        &self,
        target: &TargetId,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Silence>, StoreError> {
        let target = target.0.clone();
        let (from, to) = (from.timestamp(), to.timestamp());
        self.read(move |conn| {
            let q = |e: rusqlite::Error| StoreError::Query("silences".into(), e.to_string());
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {SILENCE_COLUMNS} FROM silences
                      WHERE target_id = ?1 AND starts_at < ?3 AND ends_at > ?2
                      ORDER BY starts_at, id"
                ))
                .map_err(q)?;
            let rows = stmt
                .query_map(rusqlite::params![target, from, to], silence_from_row)
                .map_err(q)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(q)?;
            rows.into_iter().collect()
        })
        .await
    }

    async fn open_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        detected_at: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let pk = DiagnosisKey::new(incident, diagnoser);
        let detected_at = detected_at.timestamp();
        self.write(move |conn| {
            let added = conn
                .execute(
                    "INSERT OR IGNORE INTO diagnoses
                         (target_id, plugin_id, metric_id, started_at, diagnoser, pending,
                          detected_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
                    rusqlite::params![
                        pk.target,
                        pk.plugin,
                        pk.metric,
                        pk.started_at,
                        pk.diagnoser,
                        detected_at
                    ],
                )
                .map_err(|e| pk.query(e))?;
            Ok(added == 1)
        })
        .await
    }

    async fn finish_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        verdict: &Verdict,
    ) -> Result<(), StoreError> {
        let pk = DiagnosisKey::new(incident, diagnoser);
        let verdict = encode_verdict(verdict).map_err(|e| pk.query(e))?;
        self.write(move |conn| {
            let updated = conn
                .execute(
                    &format!("UPDATE diagnoses SET pending = 0, verdict = ?6 WHERE {DIAGNOSIS_PK}"),
                    rusqlite::params![
                        pk.target,
                        pk.plugin,
                        pk.metric,
                        pk.started_at,
                        pk.diagnoser,
                        verdict
                    ],
                )
                .map_err(|e| pk.query(e))?;
            if updated == 0 {
                return Err(pk.not_found());
            }
            Ok(())
        })
        .await
    }

    async fn diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
    ) -> Result<Option<DiagnosisRow>, StoreError> {
        let pk = DiagnosisKey::new(incident, diagnoser);
        self.read(move |conn| {
            let raw = conn
                .query_row(
                    &format!("SELECT {DIAGNOSIS_COLUMNS} FROM diagnoses WHERE {DIAGNOSIS_PK}"),
                    rusqlite::params![pk.target, pk.plugin, pk.metric, pk.started_at, pk.diagnoser],
                    raw_diagnosis,
                )
                .optional()
                .map_err(|e| pk.query(e))?;
            raw.map(decode_diagnosis).transpose()
        })
        .await
    }

    async fn diagnoses_since(&self, from: DateTime<Utc>) -> Result<Vec<DiagnosisRow>, StoreError> {
        let from = from.timestamp();
        self.read(move |conn| {
            diagnosis_rows(
                conn,
                "started_at >= ?1",
                rusqlite::params![from],
                "diagnoses since",
            )
        })
        .await
    }

    async fn pending_diagnoses(&self) -> Result<Vec<DiagnosisRow>, StoreError> {
        self.read(move |conn| diagnosis_rows(conn, "pending != 0", [], "pending diagnoses"))
            .await
    }

    async fn note_delivered(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        notifiers: &[(String, Option<String>)],
    ) -> Result<(), StoreError> {
        let pk = DiagnosisKey::new(incident, diagnoser);
        let notifiers = notifiers.to_vec();
        self.write(move |conn| {
            let tx = conn.transaction().map_err(|e| pk.query(e))?;
            let stored: Option<String> = tx
                .query_row(
                    &format!("SELECT delivered_to FROM diagnoses WHERE {DIAGNOSIS_PK}"),
                    rusqlite::params![pk.target, pk.plugin, pk.metric, pk.started_at, pk.diagnoser],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| pk.query(e))?;
            let Some(stored) = stored else {
                return Err(pk.not_found());
            };
            let mut delivered = decode_delivered(&stored).map_err(|e| pk.corrupt(e))?;
            for notifier in notifiers {
                if !delivered.contains(&notifier) {
                    delivered.push(notifier);
                }
            }
            let delivered = serde_json::to_string(&delivered).map_err(|e| pk.query(e))?;
            tx.execute(
                &format!("UPDATE diagnoses SET delivered_to = ?6 WHERE {DIAGNOSIS_PK}"),
                rusqlite::params![
                    pk.target,
                    pk.plugin,
                    pk.metric,
                    pk.started_at,
                    pk.diagnoser,
                    delivered
                ],
            )
            .map_err(|e| pk.query(e))?;
            tx.commit().map_err(|e| pk.query(e))
        })
        .await
    }

    async fn find_group(
        &self,
        target: &TargetId,
        cause: Cause,
        explained_by: Option<i64>,
        opened_since: DateTime<Utc>,
    ) -> Result<Option<GroupRow>, StoreError> {
        let target = target.0.clone();
        let opened_since = opened_since.timestamp();
        self.read(move |conn| {
            let q =
                |e: rusqlite::Error| StoreError::Query("diagnosis_groups".into(), e.to_string());
            // `?2 IS NOT NULL AND explained_by IS ?2` is 0 or 1, never NULL,
            // so it both matches and ranks by the explaining event.
            let raw = conn
                .query_row(
                    &format!(
                        "SELECT {GROUP_COLUMNS} FROM diagnosis_groups
                          WHERE cause = ?1
                            AND ((?2 IS NOT NULL AND explained_by IS ?2)
                                 OR (target_id = ?3 AND opened_at >= ?4))
                          ORDER BY (?2 IS NOT NULL AND explained_by IS ?2) DESC, id DESC
                          LIMIT 1"
                    ),
                    rusqlite::params![cause.tag(), explained_by, target, opened_since],
                    raw_group,
                )
                .optional()
                .map_err(q)?;
            raw.map(decode_group).transpose()
        })
        .await
    }

    async fn assign_group(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        choice: GroupChoice,
    ) -> Result<GroupRow, StoreError> {
        let pk = DiagnosisKey::new(incident, diagnoser);
        self.write(move |conn| {
            // One transaction: a refused assignment leaves no new group.
            let tx = conn.transaction().map_err(|e| pk.query(e))?;
            let exists = tx
                .query_row(
                    &format!("SELECT 1 FROM diagnoses WHERE {DIAGNOSIS_PK}"),
                    rusqlite::params![pk.target, pk.plugin, pk.metric, pk.started_at, pk.diagnoser],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| pk.query(e))?
                .is_some();
            if !exists {
                return Err(pk.not_found());
            }
            let id = match choice {
                GroupChoice::New {
                    target,
                    cause,
                    explained_by,
                    opened_at,
                } => {
                    tx.execute(
                        "INSERT INTO diagnosis_groups (target_id, cause, explained_by, opened_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![
                            target.0,
                            cause.tag(),
                            explained_by,
                            opened_at.timestamp()
                        ],
                    )
                    .map_err(|e| pk.query(e))?;
                    tx.last_insert_rowid()
                }
                GroupChoice::Join(id) => id,
            };
            let group = read_group(&tx, id)?.ok_or_else(|| group_not_found(id))?;
            tx.execute(
                &format!("UPDATE diagnoses SET group_id = ?6 WHERE {DIAGNOSIS_PK}"),
                rusqlite::params![
                    pk.target,
                    pk.plugin,
                    pk.metric,
                    pk.started_at,
                    pk.diagnoser,
                    id
                ],
            )
            .map_err(|e| pk.query(e))?;
            tx.commit().map_err(|e| pk.query(e))?;
            Ok(group)
        })
        .await
    }

    async fn group(&self, id: i64) -> Result<Option<GroupRow>, StoreError> {
        self.read(move |conn| read_group(conn, id)).await
    }

    async fn group_members(&self, id: i64) -> Result<Vec<IncidentRef>, StoreError> {
        self.read(move |conn| {
            let q = |e: rusqlite::Error| {
                StoreError::Query(format!("diagnosis group {id}"), e.to_string())
            };
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT target_id, plugin_id, metric_id, started_at
                       FROM diagnoses
                      WHERE group_id = ?1
                      ORDER BY started_at, target_id, plugin_id, metric_id",
                )
                .map_err(q)?;
            let raws = stmt
                .query_map(rusqlite::params![id], |row| {
                    Ok((
                        TargetKey::new(
                            TargetId(row.get(0)?),
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ),
                        row.get::<_, i64>(3)?,
                    ))
                })
                .map_err(q)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(q)?;
            raws.into_iter()
                .map(|(key, started_at)| {
                    let started_at = to_utc(started_at, &key)?;
                    Ok(IncidentRef { key, started_at })
                })
                .collect()
        })
        .await
    }

    async fn mark_followup_sent(&self, id: i64, at: DateTime<Utc>) -> Result<bool, StoreError> {
        let at = at.timestamp();
        self.write(move |conn| {
            // The `IS NULL` guard is the whole promise: of racing callers, or
            // a caller after a restart, only the first sees a row changed.
            let updated = conn
                .execute(
                    "UPDATE diagnosis_groups SET followup_sent_at = ?2
                      WHERE id = ?1 AND followup_sent_at IS NULL",
                    rusqlite::params![id, at],
                )
                .map_err(|e| StoreError::Query(format!("diagnosis group {id}"), e.to_string()))?;
            Ok(updated == 1)
        })
        .await
    }

    async fn answer_group(&self, id: i64, answer: &AnswerRecord) -> Result<(), StoreError> {
        let answer = answer.clone();
        self.write(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE diagnosis_groups SET answer = ?2, answered_by = ?3, answered_at = ?4
                      WHERE id = ?1",
                    rusqlite::params![id, answer.answer.tag(), answer.by, answer.at.timestamp()],
                )
                .map_err(|e| StoreError::Query(format!("diagnosis group {id}"), e.to_string()))?;
            if updated == 0 {
                return Err(group_not_found(id));
            }
            Ok(())
        })
        .await
    }

    async fn record_signal(
        &self,
        target: &TargetId,
        plugin_id: &str,
        signal: &Signal,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let target = target.clone();
        let plugin_id = plugin_id.to_string();
        let signal = signal.clone();

        self.write(move |conn| {
            let query = |e: rusqlite::Error| StoreError::Query(target.to_string(), e.to_string());
            // One transaction, so the read of the open episode and the write
            // that extends it cannot interleave with another writer.
            let tx = conn.transaction().map_err(query)?;

            let latest = tx
                .query_row(
                    "SELECT id, at, last_at, count, severity, summary, detail
                       FROM signals
                      WHERE target_id = ?1 AND plugin_id = ?2 AND analyst_id = ?3
                      ORDER BY last_at DESC, id DESC
                      LIMIT 1",
                    rusqlite::params![target.0, plugin_id, signal.analyst_id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, Option<String>>(6)?,
                        ))
                    },
                )
                .optional()
                .map_err(query)?;

            let open = match latest {
                None => None,
                Some((id, first_at, last_at, count, severity, summary, detail)) => Some((
                    id,
                    Episode {
                        first_at: to_utc_id(first_at, &target)?,
                        last_at: to_utc_id(last_at, &target)?,
                        count: u64::try_from(count).map_err(|_| {
                            StoreError::Corrupt(target.to_string(), format!("episode count {count}"))
                        })?,
                        severity: severity_from_tag(&severity).ok_or_else(|| {
                            StoreError::Corrupt(target.to_string(), format!("severity {severity:?}"))
                        })?,
                        summary,
                        detail,
                    },
                )),
            };

            let write = extend_or_open(open.as_ref().map(|(_, e)| e), &signal, at);
            match (write, open.map(|(id, _)| id)) {
                (EpisodeWrite::Extend(e), Some(id)) => {
                    tx.execute(
                        "UPDATE signals
                            SET last_at = ?1, count = ?2, severity = ?3, summary = ?4, detail = ?5
                          WHERE id = ?6",
                        rusqlite::params![
                            e.last_at.timestamp(),
                            i64::try_from(e.count).unwrap_or(i64::MAX),
                            e.severity.tag(),
                            e.summary,
                            e.detail,
                            id,
                        ],
                    )
                    .map_err(query)?;
                }
                // `extend_or_open` extends only an open episode, so an
                // `Extend` with no row cannot happen; were it to, the episode
                // is still written whole rather than dropped.
                (EpisodeWrite::Open(e), _) | (EpisodeWrite::Extend(e), None) => {
                    tx.execute(
                        "INSERT INTO signals
                             (target_id, plugin_id, analyst_id, at, last_at, count, severity, summary, detail)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        rusqlite::params![
                            target.0,
                            plugin_id,
                            signal.analyst_id,
                            e.first_at.timestamp(),
                            e.last_at.timestamp(),
                            i64::try_from(e.count).unwrap_or(i64::MAX),
                            e.severity.tag(),
                            e.summary,
                            e.detail,
                        ],
                    )
                    .map_err(query)?;
                }
            }
            tx.commit().map_err(query)
        })
        .await
    }

    async fn signals(&self, id: &TargetId, limit: i64) -> Result<Vec<SignalRow>, StoreError> {
        let id = id.clone();
        let limit = limit.clamp(1, 1000);

        self.read(move |conn| {
            // Newest episode first, by its latest signal. Times are whole
            // seconds; same-second rows tie-break on `id DESC` so "newest
            // first" still holds within a second, not just across seconds.
            let sql = format!(
                "SELECT {SIGNAL_COLUMNS}
                   FROM signals
                  WHERE target_id = ?1
                  ORDER BY last_at DESC, id DESC
                  LIMIT ?2"
            );
            signal_rows(conn, &sql, rusqlite::params![id.0, limit], &id.to_string())
        })
        .await
    }

    async fn recent_signals(
        &self,
        targets: &[TargetId],
        limit: i64,
    ) -> Result<Vec<SignalRow>, StoreError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = targets.iter().map(|t| t.0.clone()).collect();
        let limit = limit.clamp(1, 1000);

        self.read(move |conn| {
            // One bound parameter per target, then the limit, so no target
            // name is ever spliced into the SQL. Filtering in the query, not
            // after it, keeps a removed target's rows from using up the page.
            let marks = vec!["?"; ids.len()].join(", ");
            let sql = format!(
                "SELECT {SIGNAL_COLUMNS}
                   FROM signals
                  WHERE target_id IN ({marks})
                  ORDER BY last_at DESC, id DESC
                  LIMIT ?"
            );
            let mut params: Vec<rusqlite::types::Value> =
                ids.into_iter().map(rusqlite::types::Value::Text).collect();
            params.push(rusqlite::types::Value::Integer(limit));
            signal_rows(conn, &sql, rusqlite::params_from_iter(params), "signals")
        })
        .await
    }

    async fn save_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
        checkpoint: &Checkpoint,
        steps: u64,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let target = target.clone();
        let plugin_id = plugin_id.to_string();
        let analyst_id = analyst_id.to_string();
        let checkpoint = checkpoint.clone();
        // SQLite integers are signed; a step count past `i64::MAX` is only
        // informational, so it saturates rather than failing the save.
        let steps = i64::try_from(steps).unwrap_or(i64::MAX);

        self.write(move |conn| {
            conn.execute(
                "INSERT INTO analyst_state
                         (target_id, plugin_id, analyst_id, format, state, steps, saved_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(target_id, plugin_id, analyst_id) DO UPDATE SET
                         format = excluded.format,
                         state = excluded.state,
                         steps = excluded.steps,
                         saved_at = excluded.saved_at",
                rusqlite::params![
                    target.0,
                    plugin_id,
                    analyst_id,
                    checkpoint.format,
                    checkpoint.bytes,
                    steps,
                    at.timestamp(),
                ],
            )
            .map_err(|e| StoreError::Query(target.to_string(), e.to_string()))?;
            Ok(())
        })
        .await
    }

    async fn load_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
    ) -> Result<Option<Checkpoint>, StoreError> {
        let target = target.clone();
        let plugin_id = plugin_id.to_string();
        let analyst_id = analyst_id.to_string();

        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT format, state FROM analyst_state
                      WHERE target_id = ?1 AND plugin_id = ?2 AND analyst_id = ?3",
                    rusqlite::params![target.0, plugin_id, analyst_id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                )
                .optional()
                .map_err(|e| StoreError::Query(target.to_string(), e.to_string()))?;
            match row {
                None => Ok(None),
                Some((format, bytes)) => {
                    let format = u32::try_from(format).map_err(|_| {
                        StoreError::Corrupt(
                            target.to_string(),
                            format!("checkpoint format {format}"),
                        )
                    })?;
                    Ok(Some(Checkpoint { format, bytes }))
                }
            }
        })
        .await
    }

    async fn add_silence(&self, silence: &NewSilence) -> Result<Silence, StoreError> {
        let silence = silence.clone();

        self.write(move |conn| {
            conn.execute(
                "INSERT INTO silences (target_id, starts_at, ends_at, reason, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    silence.target.as_ref().map(|t| t.0.clone()),
                    silence.starts_at.timestamp(),
                    silence.ends_at.timestamp(),
                    silence.reason,
                    silence.created_at.timestamp(),
                ],
            )
            .map_err(|e| StoreError::Query("silences".into(), e.to_string()))?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                &format!("SELECT {SILENCE_COLUMNS} FROM silences WHERE id = ?1"),
                [id],
                silence_from_row,
            )
            .map_err(|e| StoreError::Query("silences".into(), e.to_string()))?
        })
        .await
    }

    async fn silences(&self, now: DateTime<Utc>) -> Result<Vec<Silence>, StoreError> {
        let now = now.timestamp();

        self.read(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {SILENCE_COLUMNS} FROM silences
                      WHERE (starts_at <= ?1 AND ends_at > ?1) OR starts_at > ?1
                      ORDER BY starts_at, id"
                ))
                .map_err(|e| StoreError::Query("silences".into(), e.to_string()))?;
            let rows = stmt
                .query_map([now], silence_from_row)
                .map_err(|e| StoreError::Query("silences".into(), e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| StoreError::Query("silences".into(), e.to_string()))?;
            rows.into_iter().collect()
        })
        .await
    }

    async fn end_silence(&self, id: i64, now: DateTime<Utc>) -> Result<(), StoreError> {
        let now = now.timestamp();

        self.write(move |conn| {
            let query = |e: rusqlite::Error| StoreError::Query("silences".into(), e.to_string());
            let tx = conn.transaction().map_err(query)?;
            let row: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT starts_at, ends_at FROM silences WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(query)?;
            match row {
                // Upcoming: it never held anything, so cancelling deletes it.
                Some((starts_at, _)) if starts_at > now => {
                    tx.execute("DELETE FROM silences WHERE id = ?1", [id])
                        .map_err(query)?;
                }
                // Active: it ends now, and stays on record until pruned.
                Some((_, ends_at)) if ends_at > now => {
                    tx.execute("UPDATE silences SET ends_at = ?2 WHERE id = ?1", [id, now])
                        .map_err(query)?;
                }
                _ => return Err(StoreError::NotFound(format!("silence {id}"))),
            }
            tx.commit().map_err(query)
        })
        .await
    }

    async fn active_silence(
        &self,
        target: &TargetId,
        at: DateTime<Utc>,
    ) -> Result<Option<Silence>, StoreError> {
        let target = target.clone();
        let at = at.timestamp();

        self.read(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {SILENCE_COLUMNS} FROM silences
                          WHERE (target_id = ?1 OR target_id IS NULL)
                            AND starts_at <= ?2 AND ends_at > ?2
                          ORDER BY ends_at DESC, id DESC
                          LIMIT 1"
                ),
                rusqlite::params![target.0, at],
                silence_from_row,
            )
            .optional()
            .map_err(|e| StoreError::Query(target.to_string(), e.to_string()))?
            .transpose()
        })
        .await
    }

    async fn record_checkin(
        &self,
        token_hash: &str,
        kind: CheckInKind,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let held_hash = token_hash.to_string();
        let held_reason = reason.map(str::to_string);
        let held_at = now;
        let token_hash = token_hash.to_string();
        let reason = reason.map(str::to_string);
        let now = now.timestamp_millis();

        self.write(move |conn| {
            match kind {
                CheckInKind::Ok => conn.execute(
                    "INSERT INTO checkins (token_hash, first_seen, last_ok_ms)
                         VALUES (?1, ?2, ?2)
                     ON CONFLICT(token_hash) DO UPDATE SET last_ok_ms = excluded.last_ok_ms",
                    rusqlite::params![token_hash, now],
                ),
                CheckInKind::Fail => conn.execute(
                    "INSERT INTO checkins (token_hash, first_seen, last_fail_ms, fail_reason)
                         VALUES (?1, ?2, ?2, ?3)
                     ON CONFLICT(token_hash) DO UPDATE
                         SET last_fail_ms = excluded.last_fail_ms,
                             fail_reason = excluded.fail_reason",
                    rusqlite::params![token_hash, now, reason],
                ),
            }
            .map(|_| ())
            .map_err(|e| StoreError::Query("checkins".into(), e.to_string()))
        })
        .await
        .inspect_err(|_| {
            self.held_checkins
                .refused(&held_hash, kind, held_reason.as_deref(), held_at);
        })
    }

    async fn checkin(&self, token_hash: &str) -> Result<Option<CheckInRow>, StoreError> {
        let held_hash = token_hash.to_string();
        let token_hash = token_hash.to_string();

        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT first_seen, last_ok_ms, last_fail_ms, fail_reason
                       FROM checkins WHERE token_hash = ?1",
                    [token_hash],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Option<i64>>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| StoreError::Query("checkins".into(), e.to_string()))?;
            row.map(|(first_seen, last_ok, last_fail, fail_reason)| {
                Ok(CheckInRow {
                    first_seen: from_millis(first_seen)?,
                    last_ok: last_ok.map(from_millis).transpose()?,
                    last_fail: last_fail.map(from_millis).transpose()?,
                    fail_reason,
                })
            })
            .transpose()
        })
        .await
        .map(|row| self.held_checkins.lay_over(&held_hash, row))
    }

    async fn note_first_seen(
        &self,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, StoreError> {
        let token_hash = token_hash.to_string();
        let now = now.timestamp_millis();

        let first_seen = self
            .write(move |conn| {
                let query =
                    |e: rusqlite::Error| StoreError::Query("checkins".into(), e.to_string());
                conn.execute(
                    "INSERT INTO checkins (token_hash, first_seen) VALUES (?1, ?2)
                     ON CONFLICT(token_hash) DO NOTHING",
                    rusqlite::params![token_hash, now],
                )
                .map_err(query)?;
                conn.query_row(
                    "SELECT first_seen FROM checkins WHERE token_hash = ?1",
                    [token_hash],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(query)
            })
            .await?;
        from_millis(first_seen)
    }

    async fn ping(&self, now: DateTime<Utc>) -> Result<(), PingError> {
        self.read(|c| {
            c.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|_| ())
            .map_err(|e| StoreError::Query("ping".into(), e.to_string()))
        })
        .await
        .map_err(PingError::Read)?;
        let at = now.timestamp();
        self.write(move |c| {
            c.execute(
                "INSERT INTO heartbeat (id, at) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET at = excluded.at",
                [at],
            )
            .map(|_| ())
            .map_err(|e| StoreError::Query("heartbeat".into(), e.to_string()))
        })
        .await
        .map_err(PingError::Write)
    }

    async fn rename_target(&self, old: &TargetId, new: &TargetId) -> Result<(), StoreError> {
        if old == new {
            return Ok(());
        }
        let old_id = old.0.clone();
        let new_id = new.0.clone();
        self.write(move |conn| {
            let query = |e: rusqlite::Error| {
                StoreError::Query(format!("rename target {old_id} -> {new_id}"), e.to_string())
            };
            let tx = conn.unchecked_transaction().map_err(query)?;
            tx.execute(
                "UPDATE probe_results SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE OR REPLACE target_state SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE signals SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE OR REPLACE analyst_state SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE silences SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE state_changes SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE diagnosis_groups SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;
            tx.execute(
                "UPDATE OR REPLACE diagnoses SET target_id = ?2 WHERE target_id = ?1",
                rusqlite::params![old_id, new_id],
            )
            .map_err(query)?;

            // Exporter scope references in stored change events (`systemd:<old>/...`, `docker:<old>/...`).
            for prefix in ["systemd:", "docker:"] {
                let old_prefix = format!("{prefix}{old_id}/");
                let new_prefix = format!("{prefix}{new_id}/");
                let old_len = old_prefix.chars().count() as i64;
                tx.execute(
                    "UPDATE OR IGNORE change_events
                     SET scope = ?2 || substr(scope, ?3)
                     WHERE substr(scope, 1, ?4) = ?1",
                    rusqlite::params![old_prefix, new_prefix, old_len + 1, old_len],
                )
                .map_err(query)?;
            }

            // Update any stored `shared_with` co-failure references inside verdict JSON.
            let mut updates: Vec<(String, String, String, String, i64, String)> = Vec::new();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT target_id, plugin_id, metric_id, started_at, diagnoser, verdict
                         FROM diagnoses
                         WHERE verdict IS NOT NULL AND instr(verdict, ?1) > 0",
                    )
                    .map_err(query)?;
                let rows = stmt
                    .query_map([&old_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    })
                    .map_err(query)?;
                for row in rows {
                    let (target_id, plugin_id, metric_id, started_at, diagnoser, json) =
                        row.map_err(query)?;
                    if let Ok(mut stored) = serde_json::from_str::<StoredVerdict>(&json) {
                        let mut changed = false;
                        for co in &mut stored.shared_with {
                            if co.target == old_id {
                                co.target = new_id.clone();
                                co.target_name = new_id.clone();
                                changed = true;
                            }
                        }
                        if changed {
                            if let Ok(updated) = serde_json::to_string(&stored) {
                                updates.push((
                                    updated, target_id, plugin_id, metric_id, started_at, diagnoser,
                                ));
                            }
                        }
                    }
                }
            }
            for (verdict, target_id, plugin_id, metric_id, started_at, diagnoser) in updates {
                tx.execute(
                    "UPDATE diagnoses SET verdict = ?1
                     WHERE target_id = ?2 AND plugin_id = ?3 AND metric_id = ?4
                       AND started_at = ?5 AND diagnoser = ?6",
                    rusqlite::params![
                        verdict, target_id, plugin_id, metric_id, started_at, diagnoser
                    ],
                )
                .map_err(query)?;
            }

            tx.commit().map_err(query)
        })
        .await?;
        self.held.rename_target(old, new);
        Ok(())
    }

    async fn oldest_kept_probe(&self) -> Result<Option<DateTime<Utc>>, StoreError> {
        self.read(|conn| {
            let at: Option<i64> = conn
                .query_row(
                    "SELECT at FROM probe_results ORDER BY id LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| StoreError::Query("oldest kept probe".into(), e.to_string()))?;
            at.map(|epoch| {
                Utc.timestamp_opt(epoch, 0).single().ok_or_else(|| {
                    StoreError::Corrupt(
                        "oldest kept probe".into(),
                        format!("invalid timestamp {epoch}"),
                    )
                })
            })
            .transpose()
        })
        .await
    }

    async fn prune(&self, keep: Duration) -> Result<u64, StoreError> {
        let path = self.path.clone();

        // `keep` is how much history to retain, so the fallback on a failed
        // conversion must err toward keeping everything, not deleting
        // everything. `i64::MIN` as the cutoff means "nothing is older than
        // this", so the DELETE below matches no rows. `from_std` only fails
        // for a `Duration` wider than `chrono::Duration` can represent (far
        // beyond any real retention window), but a caller-controlled
        // conversion failure must never silently become "delete all data".
        let cutoff = match chrono::Duration::from_std(keep) {
            Ok(keep) => (Utc::now() - keep).timestamp(),
            Err(e) => {
                warn!(
                    error = %e,
                    "prune's retention window could not be represented; keeping all data this round rather than deleting it"
                );
                i64::MIN
            }
        };

        // Not `write`: the loop must let the writer go between batches, so
        // probe writes interleave with a long prune instead of queueing
        // behind one delete of every old row.
        let writer = Arc::clone(&self.writer);
        let batch = self.prune_batch;
        let hook = self
            .prune_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        tokio::task::spawn_blocking(move || {
            let lock = || {
                writer
                    .lock()
                    .map_err(|_| StoreError::Open(path.clone(), "connection mutex poisoned".into()))
            };
            let limit = i64::try_from(batch).unwrap_or(i64::MAX);

            // The old state changes the home page still reads: every row
            // `changes(cutoff)` returns from before the cutoff, so an
            // incident or BEACON fault open at the cutoff keeps its rows
            // back to its opening. Chosen once, before any delete: deleting
            // part of a closed incident (its recovery first) would make it
            // look open to a later choice. A JSON array, which SQLite reads
            // with `json_each`.
            let spared = {
                let conn = lock()?;
                let ids: Vec<String> = look_back(&conn, cutoff)?
                    .iter()
                    .map(|r| r.id.to_string())
                    .collect();
                format!("[{}]", ids.join(","))
            };

            let mut probes_removed = 0usize;
            let mut changes_removed = 0usize;
            loop {
                let (removed, changes) = {
                    let mut conn = lock()?;
                    let tx = conn
                        .transaction()
                        .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

                    // Deleting from probe_results cascades to probe_samples
                    // via ON DELETE CASCADE, which requires PRAGMA
                    // foreign_keys=ON (set at connection-open time) to
                    // actually fire.
                    let removed = tx
                        .execute(
                            "DELETE FROM probe_results
                              WHERE id IN (SELECT id FROM probe_results WHERE at < ?1 LIMIT ?2)",
                            rusqlite::params![cutoff, limit],
                        )
                        .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

                    let changes = tx
                        .execute(
                            "DELETE FROM state_changes
                              WHERE id IN (SELECT id FROM state_changes
                                            WHERE at < ?1
                                              AND id NOT IN (SELECT value FROM json_each(?3))
                                            LIMIT ?2)",
                            rusqlite::params![cutoff, limit, spared],
                        )
                        .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

                    tx.commit()
                        .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;
                    (removed, changes)
                };
                probes_removed += removed;
                changes_removed += changes;
                if let Some(hook) = &hook {
                    hook();
                }
                if removed < batch && changes < batch {
                    break;
                }
            }

            let mut conn = lock()?;
            let tx = conn
                .transaction()
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            let signals_removed = tx
                .execute(
                    // By `last_at`, so an episode still running is kept
                    // however long ago it opened.
                    "DELETE FROM signals WHERE last_at < ?1",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            let states_removed = tx
                .execute(
                    // By `saved_at`: a running host saves every few minutes,
                    // so only a removed target's state (or one whose analyst
                    // was dropped) ages out.
                    "DELETE FROM analyst_state WHERE saved_at < ?1",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            let silences_removed = tx
                .execute(
                    // By `ends_at`, so an active or upcoming silence is kept
                    // however long ago it was created.
                    "DELETE FROM silences WHERE ends_at < ?1",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            // The cause verifier's rows live as long as the state changes
            // they explain. A diagnosis goes once its incident's opening row
            // has: an incident open at the cutoff keeps its opening (spared
            // above), so its diagnosis stays. A group goes with its last
            // diagnosis (an old one with none left), and a change event
            // goes when it is old and no kept group is explained by it.
            let diagnoses_removed = tx
                .execute(
                    "DELETE FROM diagnoses
                      WHERE started_at < ?1
                        AND NOT EXISTS (
                            SELECT 1 FROM state_changes s
                             WHERE s.target_id = diagnoses.target_id
                               AND s.plugin_id = diagnoses.plugin_id
                               AND s.metric_id = diagnoses.metric_id
                               AND s.kind = 'state'
                               AND s.at = diagnoses.started_at)",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            let groups_removed = tx
                .execute(
                    "DELETE FROM diagnosis_groups
                      WHERE opened_at < ?1
                        AND id NOT IN (SELECT group_id FROM diagnoses
                                        WHERE group_id IS NOT NULL)",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            let events_removed = tx
                .execute(
                    "DELETE FROM change_events
                      WHERE at < ?1
                        AND id NOT IN (SELECT explained_by FROM diagnosis_groups
                                        WHERE explained_by IS NOT NULL)",
                    rusqlite::params![cutoff],
                )
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            tx.commit()
                .map_err(|e| StoreError::Open(path.clone(), e.to_string()))?;

            Ok((probes_removed
                + changes_removed
                + signals_removed
                + states_removed
                + silences_removed
                + diagnoses_removed
                + groups_removed
                + events_removed) as u64)
        })
        .await
        .map_err(|e| StoreError::Open(self.path.clone(), e.to_string()))?
    }
}

/// One diagnosis row's primary key, as bound to `DIAGNOSIS_PK`'s `?1..?5`.
/// `started_at` is whole seconds, as every incident lookup truncates it.
struct DiagnosisKey {
    target: String,
    plugin: String,
    metric: String,
    started_at: i64,
    diagnoser: String,
}

impl DiagnosisKey {
    fn new(incident: &IncidentRef, diagnoser: &str) -> Self {
        Self {
            target: incident.key.target.0.clone(),
            plugin: incident.key.plugin.clone(),
            metric: incident.key.metric.clone(),
            started_at: incident.started_at.timestamp(),
            diagnoser: diagnoser.to_string(),
        }
    }

    /// How errors name the row.
    fn name(&self) -> String {
        format!(
            "diagnosis of {}/{}/{} at {} by {}",
            self.target, self.plugin, self.metric, self.started_at, self.diagnoser
        )
    }

    fn query(&self, e: impl std::fmt::Display) -> StoreError {
        StoreError::Query(self.name(), e.to_string())
    }

    fn corrupt(&self, e: impl std::fmt::Display) -> StoreError {
        StoreError::Corrupt(self.name(), e.to_string())
    }

    fn not_found(&self) -> StoreError {
        StoreError::NotFound(self.name())
    }
}

/// The `diagnoses` primary key, bound as `?1..?5` in `DiagnosisKey` order.
const DIAGNOSIS_PK: &str = "target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
    AND started_at = ?4 AND diagnoser = ?5";

/// The `diagnoses` columns `raw_diagnosis` reads, in its order.
const DIAGNOSIS_COLUMNS: &str = "target_id, plugin_id, metric_id, started_at, diagnoser, pending, \
     verdict, group_id, delivered_to, detected_at";

/// One `diagnoses` row as stored, before its columns are checked.
struct RawDiagnosis {
    key: TargetKey,
    started_at: i64,
    diagnoser: String,
    pending: i64,
    verdict: Option<String>,
    group: Option<i64>,
    delivered_to: String,
    detected_at: i64,
}

/// One row selected as `DIAGNOSIS_COLUMNS`.
fn raw_diagnosis(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawDiagnosis> {
    Ok(RawDiagnosis {
        key: TargetKey::new(
            TargetId(row.get(0)?),
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ),
        started_at: row.get(3)?,
        diagnoser: row.get(4)?,
        pending: row.get(5)?,
        verdict: row.get(6)?,
        group: row.get(7)?,
        delivered_to: row.get(8)?,
        detected_at: row.get(9)?,
    })
}

/// A stored diagnosis, its times, verdict and notifier list checked. A
/// verdict or list this build cannot read is `StoreError::Corrupt`.
fn decode_diagnosis(raw: RawDiagnosis) -> Result<DiagnosisRow, StoreError> {
    let corrupt = |what: String| {
        StoreError::Corrupt(
            format!("diagnosis of {} by {}", raw.key, raw.diagnoser),
            what,
        )
    };
    let started_at = to_utc(raw.started_at, &raw.key)?;
    let detected_at = to_utc(raw.detected_at, &raw.key)?;
    let verdict = match &raw.verdict {
        Some(json) => Some(decode_verdict(json).map_err(corrupt)?),
        None => None,
    };
    let delivered_to = decode_delivered(&raw.delivered_to).map_err(corrupt)?;
    Ok(DiagnosisRow {
        incident: IncidentRef {
            key: raw.key.clone(),
            started_at,
        },
        diagnoser: raw.diagnoser.clone(),
        pending: raw.pending != 0,
        verdict,
        group: raw.group,
        delivered_to,
        detected_at,
    })
}

/// The diagnoses matching `filter`, in `Store::diagnoses_since`'s order.
fn diagnosis_rows(
    conn: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
    what: &str,
) -> Result<Vec<DiagnosisRow>, StoreError> {
    let q = |e: rusqlite::Error| StoreError::Query(what.to_string(), e.to_string());
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {DIAGNOSIS_COLUMNS} FROM diagnoses
              WHERE {filter}
              ORDER BY started_at, target_id, plugin_id, metric_id, diagnoser"
        ))
        .map_err(q)?;
    let raws = stmt
        .query_map(params, raw_diagnosis)
        .map_err(q)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(q)?;
    raws.into_iter().map(decode_diagnosis).collect()
}

/// `delivered_to` as stored: a JSON list of `[name, host]` pairs.
fn decode_delivered(json: &str) -> Result<Vec<(String, Option<String>)>, String> {
    serde_json::from_str(json).map_err(|e| format!("delivered_to {json:?}: {e}"))
}

/// `Verdict` as stored in `diagnoses.verdict`. A private mirror, so the
/// stored JSON's shape is decided here, not by derives on the domain type,
/// and the cause is stored by its tag. Times keep their full precision.
#[derive(Serialize, Deserialize)]
struct StoredVerdict {
    cause: String,
    evidence: Vec<String>,
    explained_by: Option<i64>,
    shared_with: Vec<StoredCoFailure>,
    planned_until: Option<DateTime<Utc>>,
}

/// `CoFailure` as stored inside `StoredVerdict`.
#[derive(Serialize, Deserialize)]
struct StoredCoFailure {
    target: String,
    target_name: String,
    started_at: DateTime<Utc>,
}

fn encode_verdict(verdict: &Verdict) -> Result<String, serde_json::Error> {
    serde_json::to_string(&StoredVerdict {
        cause: verdict.cause.tag().to_string(),
        evidence: verdict.evidence.clone(),
        explained_by: verdict.explained_by,
        shared_with: verdict
            .shared_with
            .iter()
            .map(|c| StoredCoFailure {
                target: c.target.0.clone(),
                target_name: c.target_name.clone(),
                started_at: c.started_at,
            })
            .collect(),
        planned_until: verdict.planned_until,
    })
}

fn decode_verdict(json: &str) -> Result<Verdict, String> {
    let stored: StoredVerdict =
        serde_json::from_str(json).map_err(|e| format!("verdict {json:?}: {e}"))?;
    let cause = Cause::from_tag(&stored.cause)
        .ok_or_else(|| format!("unknown cause {:?}", stored.cause))?;
    Ok(Verdict {
        cause,
        evidence: stored.evidence,
        explained_by: stored.explained_by,
        shared_with: stored
            .shared_with
            .into_iter()
            .map(|c| CoFailure {
                target: TargetId(c.target),
                target_name: c.target_name,
                started_at: c.started_at,
            })
            .collect(),
        planned_until: stored.planned_until,
    })
}

/// The `diagnosis_groups` columns `raw_group` reads, in its order.
const GROUP_COLUMNS: &str = "id, target_id, cause, explained_by, opened_at, followup_sent_at, \
     answer, answered_by, answered_at";

/// One `diagnosis_groups` row as stored, before its columns are checked.
struct RawGroup {
    id: i64,
    target: String,
    cause: String,
    explained_by: Option<i64>,
    opened_at: i64,
    followup_sent_at: Option<i64>,
    answer: Option<String>,
    answered_by: Option<String>,
    answered_at: Option<i64>,
}

/// One row selected as `GROUP_COLUMNS`.
fn raw_group(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawGroup> {
    Ok(RawGroup {
        id: row.get(0)?,
        target: row.get(1)?,
        cause: row.get(2)?,
        explained_by: row.get(3)?,
        opened_at: row.get(4)?,
        followup_sent_at: row.get(5)?,
        answer: row.get(6)?,
        answered_by: row.get(7)?,
        answered_at: row.get(8)?,
    })
}

/// A stored group, checked. A cause or answer tag this build never writes,
/// a time out of range, or an answer missing who or when is corruption.
fn decode_group(raw: RawGroup) -> Result<GroupRow, StoreError> {
    let corrupt = |what: String| StoreError::Corrupt(format!("diagnosis group {}", raw.id), what);
    let time = |epoch: i64| {
        Utc.timestamp_opt(epoch, 0)
            .single()
            .ok_or_else(|| corrupt(format!("invalid timestamp {epoch}")))
    };
    let cause = Cause::from_tag(&raw.cause)
        .ok_or_else(|| corrupt(format!("unknown cause {:?}", raw.cause)))?;
    let answer = match (&raw.answer, &raw.answered_by, raw.answered_at) {
        (None, None, None) => None,
        (Some(answer), Some(by), Some(at)) => Some(AnswerRecord {
            answer: Answer::from_tag(answer)
                .ok_or_else(|| corrupt(format!("unknown answer {answer:?}")))?,
            by: by.clone(),
            at: time(at)?,
        }),
        _ => return Err(corrupt("an answer without who or when".into())),
    };
    Ok(GroupRow {
        id: raw.id,
        target: TargetId(raw.target.clone()),
        cause,
        explained_by: raw.explained_by,
        opened_at: time(raw.opened_at)?,
        followup_sent_at: raw.followup_sent_at.map(time).transpose()?,
        answer,
    })
}

/// Group `id`, `None` when there is none.
fn read_group(conn: &Connection, id: i64) -> Result<Option<GroupRow>, StoreError> {
    let raw = conn
        .query_row(
            &format!("SELECT {GROUP_COLUMNS} FROM diagnosis_groups WHERE id = ?1"),
            rusqlite::params![id],
            raw_group,
        )
        .optional()
        .map_err(|e| StoreError::Query(format!("diagnosis group {id}"), e.to_string()))?;
    raw.map(decode_group).transpose()
}

fn group_not_found(id: i64) -> StoreError {
    StoreError::NotFound(format!("diagnosis group {id}"))
}

/// The `silences` columns `silence_from_row` reads, in its order.
const SILENCE_COLUMNS: &str = "id, target_id, starts_at, ends_at, reason, created_at";

/// One `silences` row, selected as `SILENCE_COLUMNS`. The outer result is
/// the row read; the inner one reports a stored timestamp out of range as
/// corruption rather than panicking.
fn silence_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Silence, StoreError>> {
    let id: i64 = row.get(0)?;
    let target: Option<String> = row.get(1)?;
    let times = [row.get::<_, i64>(2)?, row.get(3)?, row.get(5)?];
    let reason: Option<String> = row.get(4)?;
    let mut utc = [DateTime::<Utc>::UNIX_EPOCH; 3];
    for (slot, epoch) in utc.iter_mut().zip(times) {
        match Utc.timestamp_opt(epoch, 0).single() {
            Some(t) => *slot = t,
            None => {
                return Ok(Err(StoreError::Corrupt(
                    format!("silence {id}"),
                    format!("invalid timestamp {epoch}"),
                )))
            }
        }
    }
    let [starts_at, ends_at, created_at] = utc;
    Ok(Ok(Silence {
        id,
        target: target.map(TargetId),
        starts_at,
        ends_at,
        reason,
        created_at,
    }))
}

/// One `change_events` row, selected as `id, at, source, action, actor,
/// summary, link, scope`. The inner result reports an action tag or a
/// timestamp this build never writes as corruption.
fn change_event_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<StoredChangeEvent, StoreError>> {
    let id: i64 = row.get(0)?;
    let at: i64 = row.get(1)?;
    let action: String = row.get(3)?;
    let corrupt = |what: String| StoreError::Corrupt(format!("change event {id}"), what);
    let Some(at) = Utc.timestamp_opt(at, 0).single() else {
        return Ok(Err(corrupt(format!("invalid timestamp {at}"))));
    };
    let Some(action) = ChangeAction::from_tag(&action) else {
        return Ok(Err(corrupt(format!("unknown action {action:?}"))));
    };
    Ok(Ok(StoredChangeEvent {
        id,
        event: ChangeEvent {
            at,
            source: row.get(2)?,
            action,
            actor: row.get(4)?,
            summary: row.get(5)?,
            link: row.get(6)?,
            scope: row.get(7)?,
        },
    }))
}

/// The `state_changes` columns `raw_change` reads, in its order.
const CHANGE_COLUMNS: &str =
    "id, target_id, plugin_id, metric_id, at, kind, from_state, to_state, reason";

/// One `state_changes` row as stored, before its columns are checked.
struct RawChange {
    id: i64,
    key: TargetKey,
    at: i64,
    kind: String,
    from: Option<String>,
    to: Option<String>,
    reason: Option<String>,
}

/// One row selected as `CHANGE_COLUMNS`.
fn raw_change(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawChange> {
    Ok(RawChange {
        id: row.get(0)?,
        key: TargetKey::new(
            TargetId(row.get(1)?),
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ),
        at: row.get(4)?,
        kind: row.get(5)?,
        from: row.get(6)?,
        to: row.get(7)?,
        reason: row.get(8)?,
    })
}

/// Check a stored row's columns and build its `ChangeRow`.
fn decode_change(raw: RawChange) -> Result<ChangeRow, StoreError> {
    let corrupt = |what: String| StoreError::Corrupt(raw.key.to_string(), what);
    let at = to_utc(raw.at, &raw.key)?;
    let state = |tag: &Option<String>, column: &str| {
        tag.as_deref()
            .and_then(HealthState::from_tag)
            .ok_or_else(|| corrupt(format!("state change {}: bad {column} {tag:?}", raw.id)))
    };
    let change = match raw.kind.as_str() {
        "state" => RecordedChange::State {
            from: state(&raw.from, "from_state")?,
            to: state(&raw.to, "to_state")?,
            reason: raw
                .reason
                .as_deref()
                .map(serde_json::from_str::<DownReason>)
                .transpose()
                .map_err(|e| corrupt(format!("state change {}: reason: {e}", raw.id)))?,
            at,
        },
        "fault_opened" => RecordedChange::FaultOpened {
            reason: raw
                .reason
                .clone()
                .ok_or_else(|| corrupt(format!("fault opening {} has no reason", raw.id)))?,
            at,
        },
        "fault_resolved" => RecordedChange::FaultResolved { at },
        other => return Err(corrupt(format!("state change {}: kind {other:?}", raw.id))),
    };
    Ok(ChangeRow {
        id: raw.id,
        key: raw.key,
        change,
    })
}

/// `Store::changes` on one connection: rows at or after `since`, plus each
/// key's rows back to the opening of the incident and of the fault open at
/// `since`, by `(at, id)`.
fn changes_since(conn: &Connection, since: i64) -> Result<Vec<ChangeRow>, StoreError> {
    let q = |e: rusqlite::Error| StoreError::Query("state_changes".into(), e.to_string());
    let mut raws = look_back(conn, since)?;

    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CHANGE_COLUMNS} FROM state_changes WHERE at >= ?1"
        ))
        .map_err(q)?;
    let recent = stmt
        .query_map([since], raw_change)
        .map_err(q)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(q)?;
    raws.extend(recent);

    raws.sort_by_key(|r| (r.at, r.id));
    raws.into_iter().map(decode_change).collect()
}

/// Every key's rows before `since` that `Store::changes` reads back: the
/// `state` rows of the incident open at `since`, from its opening, and the
/// opening row of the fault open at `since`.
fn look_back(conn: &Connection, since: i64) -> Result<Vec<RawChange>, StoreError> {
    let q = |e: rusqlite::Error| StoreError::Query("state_changes".into(), e.to_string());
    let mut keys = conn
        .prepare(
            "SELECT DISTINCT target_id, plugin_id, metric_id
               FROM state_changes WHERE at < ?1",
        )
        .map_err(q)?;
    let keys = keys
        .query_map([since], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(q)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(q)?;

    let mut rows = Vec::new();
    for (target, plugin, metric) in keys {
        let key = rusqlite::params![target, plugin, metric, since];

        let last_to: Option<Option<String>> = conn
            .query_row(
                "SELECT to_state FROM state_changes
                  WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                    AND kind = 'state' AND at < ?4
                  ORDER BY at DESC, id DESC LIMIT 1",
                key,
                |row| row.get(0),
            )
            .optional()
            .map_err(q)?;
        if matches!(last_to.flatten().as_deref(), Some("down" | "degraded")) {
            // No opening row (the incident began before the first recorded
            // row) reads every earlier state row, never none.
            let (open_at, open_id): (i64, i64) = conn
                .query_row(
                    "SELECT at, id FROM state_changes
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                        AND kind = 'state' AND at < ?4
                        AND from_state IN ('up', 'unknown')
                        AND to_state IN ('down', 'degraded')
                      ORDER BY at DESC, id DESC LIMIT 1",
                    key,
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(q)?
                .unwrap_or((i64::MIN, i64::MIN));
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {CHANGE_COLUMNS} FROM state_changes
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                        AND kind = 'state' AND at < ?4
                        AND (at > ?5 OR (at = ?5 AND id >= ?6))"
                ))
                .map_err(q)?;
            let incident = stmt
                .query_map(
                    rusqlite::params![target, plugin, metric, since, open_at, open_id],
                    raw_change,
                )
                .map_err(q)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(q)?;
            rows.extend(incident);
        }

        let last_fault = conn
            .query_row(
                &format!(
                    "SELECT {CHANGE_COLUMNS} FROM state_changes
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3
                        AND kind IN ('fault_opened', 'fault_resolved') AND at < ?4
                      ORDER BY at DESC, id DESC LIMIT 1"
                ),
                key,
                raw_change,
            )
            .optional()
            .map_err(q)?;
        rows.extend(last_fault.filter(|r| r.kind == "fault_opened"));
    }
    Ok(rows)
}

/// Convert a stored epoch to UTC, reporting corruption rather than panicking.
fn to_utc(epoch: i64, key: &TargetKey) -> Result<DateTime<Utc>, StoreError> {
    Utc.timestamp_opt(epoch, 0)
        .single()
        .ok_or_else(|| StoreError::Corrupt(key.to_string(), format!("invalid timestamp {epoch}")))
}

/// The owed recovery a state row holds: present exactly when
/// `owed_recovery_at` is a time. Any of the other three that is missing or
/// unreadable is read as that time. Never an error: a row that fails to
/// load is a check that is not evaluated, which is worse than a lost debt.
fn owed_recovery(
    at: Option<i64>,
    down_since: Option<i64>,
    ended_at: Option<i64>,
    last_attempt_at: Option<i64>,
) -> Option<crate::domain::OwedRecovery> {
    let time = |epoch: Option<i64>| Utc.timestamp_opt(epoch?, 0).single();
    let at = time(at)?;
    Some(crate::domain::OwedRecovery {
        at,
        down_since: time(down_since).unwrap_or(at),
        ended_at: time(ended_at).unwrap_or(at),
        last_attempt_at: time(last_attempt_at).unwrap_or(at),
    })
}

/// Every `(target, plugin, metric)` with a stored probe, in
/// `ORDER BY target_id, plugin_id, metric_id` order.
///
/// Each step is a `MIN` just past the previous value, which SQLite answers
/// with one seek of `probe_results_key_at_idx`: the cost is per key, not
/// per row, where `SELECT DISTINCT` would read every index entry.
fn stored_keys(conn: &Connection) -> rusqlite::Result<Vec<TargetKey>> {
    let first = |row: &rusqlite::Row<'_>| row.get::<_, Option<String>>(0);
    let mut keys = Vec::new();
    let mut target = conn.query_row("SELECT MIN(target_id) FROM probe_results", [], first)?;
    while let Some(t) = target {
        let mut plugin = conn.query_row(
            "SELECT MIN(plugin_id) FROM probe_results WHERE target_id = ?1",
            [&t],
            first,
        )?;
        while let Some(p) = plugin {
            let mut metric = conn.query_row(
                "SELECT MIN(metric_id) FROM probe_results
                  WHERE target_id = ?1 AND plugin_id = ?2",
                [&t, &p],
                first,
            )?;
            while let Some(m) = metric {
                metric = conn.query_row(
                    "SELECT MIN(metric_id) FROM probe_results
                      WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id > ?3",
                    [&t, &p, &m],
                    first,
                )?;
                keys.push(TargetKey::new(TargetId(t.clone()), p.clone(), m));
            }
            plugin = conn.query_row(
                "SELECT MIN(plugin_id) FROM probe_results WHERE target_id = ?1 AND plugin_id > ?2",
                [&t, &p],
                first,
            )?;
        }
        target = conn.query_row(
            "SELECT MIN(target_id) FROM probe_results WHERE target_id > ?1",
            [&t],
            first,
        )?;
    }
    Ok(keys)
}

/// `key`'s outcome counts since each of `[day, week, month]` (epoch
/// seconds, newest first), or `None` when it has no probe in the month.
///
/// Only 'up', 'degraded' and 'down' are counted: an unmeasured probe is
/// BEACON's fault and a skipped one had no response, so neither says
/// anything about the target's uptime. A key whose month holds nothing else
/// still appears, with every count zero.
fn uptime_row(
    conn: &Connection,
    key: TargetKey,
    [day, week, month]: [i64; 3],
) -> Result<Option<UptimeRow>, StoreError> {
    let query = |e: rusqlite::Error| StoreError::Query(key.to_string(), e.to_string());
    let (total, n) = conn
        .query_row(
            "SELECT COUNT(*),
                    SUM(at >= ?4 AND outcome = 'up'),
                    SUM(at >= ?4 AND outcome = 'degraded'),
                    SUM(at >= ?4 AND outcome = 'down'),
                    SUM(at >= ?5 AND outcome = 'up'),
                    SUM(at >= ?5 AND outcome = 'degraded'),
                    SUM(at >= ?5 AND outcome = 'down'),
                    SUM(outcome = 'up'),
                    SUM(outcome = 'degraded'),
                    SUM(outcome = 'down')
               FROM probe_results
              WHERE target_id = ?1 AND plugin_id = ?2 AND metric_id = ?3 AND at >= ?6",
            rusqlite::params![key.target.0, key.plugin, key.metric, day, week, month],
            |row| {
                // SUM over no rows is NULL; `total` then says so first.
                let mut n = [0i64; 9];
                for (i, slot) in n.iter_mut().enumerate() {
                    *slot = row.get::<_, Option<i64>>(i + 1)?.unwrap_or(0);
                }
                Ok((row.get::<_, i64>(0)?, n))
            },
        )
        .map_err(query)?;
    if total == 0 {
        return Ok(None);
    }
    let counts = |i: usize| -> Result<OutcomeCounts, StoreError> {
        Ok(OutcomeCounts {
            up: to_count(n[i], &key)?,
            degraded: to_count(n[i + 1], &key)?,
            down: to_count(n[i + 2], &key)?,
        })
    };
    Ok(Some(UptimeRow {
        day: counts(0)?,
        week: counts(3)?,
        month: counts(6)?,
        key,
    }))
}

/// Convert a stored count to `u64`, reporting corruption for a negative one.
fn to_count(n: i64, key: &TargetKey) -> Result<u64, StoreError> {
    u64::try_from(n).map_err(|_| StoreError::Corrupt(key.to_string(), format!("count {n}")))
}

/// Parse a stored `severity` tag, `None` for a tag this build never writes.
fn severity_from_tag(tag: &str) -> Option<Severity> {
    match tag {
        "info" => Some(Severity::Info),
        "warning" => Some(Severity::Warning),
        "critical" => Some(Severity::Critical),
        _ => None,
    }
}

/// The columns `signal_rows` reads, in its order.
const SIGNAL_COLUMNS: &str =
    "target_id, at, last_at, count, plugin_id, analyst_id, severity, summary, detail";

/// Run a `SELECT SIGNAL_COLUMNS FROM signals ...` query and decode its rows.
/// `context` names the read in a query error.
fn signal_rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    context: &str,
) -> Result<Vec<SignalRow>, StoreError> {
    let query = |e: rusqlite::Error| StoreError::Query(context.to_string(), e.to_string());
    let mut stmt = conn.prepare(sql).map_err(query)?;
    let rows = stmt
        .query_map(params, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })
        .map_err(query)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query)?;

    let mut out = Vec::with_capacity(rows.len());
    for (target, first_at, last_at, count, plugin_id, analyst_id, severity, summary, detail) in rows
    {
        let id = TargetId(target);
        out.push(SignalRow {
            first_at: to_utc_id(first_at, &id)?,
            last_at: to_utc_id(last_at, &id)?,
            count: u64::try_from(count).map_err(|_| {
                StoreError::Corrupt(id.to_string(), format!("episode count {count}"))
            })?,
            target_id: id,
            plugin_id,
            analyst_id,
            severity,
            summary,
            detail,
        });
    }
    Ok(out)
}

/// Convert a stored `checkins` time (Unix milliseconds) to UTC.
fn from_millis(ms: i64) -> Result<DateTime<Utc>, StoreError> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .ok_or_else(|| StoreError::Corrupt("checkins".into(), format!("invalid timestamp {ms}")))
}

/// Convert a stored epoch to UTC for a `TargetId`-only context (signals).
fn to_utc_id(epoch: i64, id: &TargetId) -> Result<DateTime<Utc>, StoreError> {
    Utc.timestamp_opt(epoch, 0)
        .single()
        .ok_or_else(|| StoreError::Corrupt(id.to_string(), format!("invalid timestamp {epoch}")))
}
