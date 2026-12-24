//! A v7 database migrates to v8 with an empty `state_changes` table and its
//! state rows kept.
//!
//! Rationale (row 4.12): the scheduler records every confirmed change in
//! `state_changes`, so every existing database must gain the table on its
//! next open without losing anything, and accept a change at once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{DownReason, HealthState, RecordedChange, TargetId, TargetKey};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{ChangeRow, Store};
use chrono::{TimeZone, Utc};
use rusqlite::Connection;

#[tokio::test]
async fn a_v7_database_opens_at_v8_and_records_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v7.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(MIGRATE_V3_TO_V4).unwrap();
        conn.execute_batch(MIGRATE_V4_TO_V5).unwrap();
        conn.execute_batch(MIGRATE_V5_TO_V6).unwrap();
        conn.execute_batch(MIGRATE_V6_TO_V7).unwrap();
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM state_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);

    let key = TargetKey::new(TargetId("shop".into()), "p", "m");
    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Down, "the state row survives");
    assert_eq!(state.consecutive_failures, 3);

    let at = Utc.timestamp_opt(1_700_000_100, 0).unwrap();
    let change = RecordedChange::State {
        from: HealthState::Up,
        to: HealthState::Down,
        reason: Some(DownReason::ConnectRefused),
        at,
    };
    store.record_change(&key, &change).await.unwrap();

    let rows = store.changes(at).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0],
        ChangeRow {
            id: rows[0].id,
            key,
            change
        }
    );
}
