//! A v10 database migrates to v11 with its state rows kept and no reminder
//! times, and the new times round-trip through the store.
//!
//! Rationale (reminders while still down, plan Task 2): when a check was
//! last reminded about is stored with the rest of its state, so a restart
//! neither repeats a reminder nor forgets one. A check that is Down when it
//! migrates has never been reminded about, so both times load empty and its
//! first reminder is timed from its Down alarm.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey, TargetState};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7, MIGRATE_V7_TO_V8, MIGRATE_V8_TO_V9, MIGRATE_V9_TO_V10,
    SCHEMA_V1,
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

#[tokio::test]
async fn a_v10_state_row_migrates_with_no_reminder_times() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v10.db");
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
        ] {
            conn.execute_batch(rung).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes,
                                       last_alert_at, last_alarm_attempt_at, outage_since)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0,
                         1700000000, 1700000000, 1699999940);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 10).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let state_columns = columns(&conn, "target_state");
    for column in ["last_reminder_at", "last_reminder_attempt_at"] {
        assert!(
            state_columns.iter().any(|c| c == column),
            "target_state has {column}: {state_columns:?}"
        );
    }

    let state = store.load_state(&key()).await.unwrap();
    assert_eq!(state.state, HealthState::Down);
    assert_eq!(state.since, at(0));
    assert_eq!(state.last_alert_at, Some(at(0)));
    assert_eq!(state.last_alarm_attempt_at, Some(at(0)));
    assert_eq!(state.outage_since, Some(at(-60)));
    assert_eq!(
        state.last_reminder_at, None,
        "a check that is Down when it migrates has never been reminded about"
    );
    assert_eq!(state.last_reminder_attempt_at, None);
}

#[tokio::test]
async fn reminder_times_round_trip_through_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let mut state = TargetState::unknown(at(0));
    state.state = HealthState::Down;
    state.last_alert_at = Some(at(0));
    state.last_alarm_attempt_at = Some(at(0));
    state.last_reminder_at = Some(at(14_400));
    state.last_reminder_attempt_at = Some(at(15_300));
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);

    // Cleared times come back empty, not as the values last stored.
    state.last_reminder_at = None;
    state.last_reminder_attempt_at = None;
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);
}
