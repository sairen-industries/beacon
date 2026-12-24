//! A v11 database migrates to v12 owing nothing, and an owed recovery
//! round-trips through the store.
//!
//! Rationale (alert delivery, plan Task 3): a recovery from Down that no
//! notifier accepted is kept on the check's state row, so a restart does not
//! lose it. A recovery sent before the upgrade is owed nothing, so every
//! existing row loads with no debt. A state row that cannot be loaded stops
//! its check being evaluated, so the new columns must never make a row
//! unloadable, even one written only in part.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, OwedRecovery, TargetId, TargetKey, TargetState};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V10_TO_V11, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4,
    MIGRATE_V4_TO_V5, MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7, MIGRATE_V7_TO_V8, MIGRATE_V8_TO_V9,
    MIGRATE_V9_TO_V10, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::Connection;

fn at(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
}

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "p", "m")
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .unwrap();
    stmt.query_map([table], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

const OWED_COLUMNS: [&str; 4] = [
    "owed_recovery_at",
    "owed_recovery_down_since",
    "owed_recovery_ended_at",
    "owed_recovery_attempt_at",
];

#[tokio::test]
async fn a_v11_state_row_migrates_owing_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v11.db");
    {
        let conn = Connection::open(&path).unwrap();
        for rung in [
            SCHEMA_V1,
            MIGRATE_V1_TO_V2,
            MIGRATE_V2_TO_V3,
            MIGRATE_V3_TO_V4,
            MIGRATE_V4_TO_V5,
            MIGRATE_V5_TO_V6,
            MIGRATE_V6_TO_V7,
            MIGRATE_V7_TO_V8,
            MIGRATE_V8_TO_V9,
            MIGRATE_V9_TO_V10,
            MIGRATE_V10_TO_V11,
        ] {
            conn.execute_batch(rung).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes,
                                       last_alert_at, last_alarm_attempt_at, outage_since,
                                       last_reminder_at)
                 VALUES ('shop', 'p', 'm', 'up', 1700000000, 0, 2,
                         1700000000, 1699990000, 1699989940, 1699996000);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 11).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let state_columns = columns(&conn, "target_state");
    for column in OWED_COLUMNS {
        assert!(
            state_columns.iter().any(|c| c == column),
            "target_state has {column}: {state_columns:?}"
        );
    }

    let state = store.load_state(&key()).await.unwrap();
    assert_eq!(state.state, HealthState::Up);
    assert_eq!(state.since, at(0));
    assert_eq!(state.last_alert_at, Some(at(0)));
    assert_eq!(state.outage_since, Some(at(-10_060)));
    assert_eq!(state.last_reminder_at, Some(at(-4_000)));
    assert_eq!(
        state.owed_recovery, None,
        "nothing is owed for a recovery sent before the upgrade"
    );
}

#[tokio::test]
async fn an_owed_recovery_round_trips_through_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let mut state = TargetState::unknown(at(0));
    state.state = HealthState::Up;
    state.outage_since = Some(at(-630));
    state.last_alert_at = Some(at(-570));
    state.owed_recovery = Some(OwedRecovery {
        at: at(0),
        down_since: at(-630),
        ended_at: at(-30),
        last_attempt_at: at(120),
    });
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);

    // A cleared debt comes back empty, not as the value last stored.
    state.owed_recovery = None;
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);
}

/// Review Focus 6: a row whose owed recovery was written only in part
/// still loads, with the missing times read as the recovery's own.
#[tokio::test]
async fn a_partly_written_owed_recovery_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let store = SqliteStore::open(&path).unwrap();
    let mut state = TargetState::unknown(at(0));
    state.state = HealthState::Up;
    store.save_state(&key(), &state).await.unwrap();

    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE target_state SET owed_recovery_at = ?1
          WHERE target_id = 'shop' AND plugin_id = 'p' AND metric_id = 'm'",
        [at(0).timestamp()],
    )
    .unwrap();

    let loaded = store.load_state(&key()).await.expect("the row still loads");
    assert_eq!(
        loaded.owed_recovery,
        Some(OwedRecovery {
            at: at(0),
            down_since: at(0),
            ended_at: at(0),
            last_attempt_at: at(0),
        })
    );
}
