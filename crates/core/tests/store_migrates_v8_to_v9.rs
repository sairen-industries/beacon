//! A v8 database migrates to v9 (and on to the current version) with an empty `checkins` table and its
//! other rows kept.
//!
//! Rationale (spec §5): the `/ping` endpoint records check-ins in
//! `checkins`, so every existing database must gain the table on its next
//! open without losing anything, and accept a check-in at once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7, MIGRATE_V7_TO_V8, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{CheckInKind, CheckInRow, Store};
use chrono::{TimeZone, Utc};
use rusqlite::Connection;

#[tokio::test]
async fn a_v8_database_opens_at_v9_and_records_checkins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v8.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(MIGRATE_V3_TO_V4).unwrap();
        conn.execute_batch(MIGRATE_V4_TO_V5).unwrap();
        conn.execute_batch(MIGRATE_V5_TO_V6).unwrap();
        conn.execute_batch(MIGRATE_V6_TO_V7).unwrap();
        conn.execute_batch(MIGRATE_V7_TO_V8).unwrap();
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);
             INSERT INTO state_changes (target_id, plugin_id, metric_id, at, kind,
                                        from_state, to_state)
                 VALUES ('shop', 'p', 'm', 1700000000, 'state', 'up', 'down');",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 8).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    // At least 9, and at this build's version: later rungs (v10, the cause
    // verifier's tables) run on the same open, so the database ends at
    // `CURRENT_VERSION`, not at 9. What this test proves is the v9 rung.
    assert!(version >= 9, "version {version}");
    assert_eq!(version, CURRENT_VERSION);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM checkins", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);

    let key = TargetKey::new(TargetId("shop".into()), "p", "m");
    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Down, "the state row survives");
    assert_eq!(state.consecutive_failures, 3);
    let changes = store
        .changes(Utc.timestamp_opt(1_700_000_000, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(changes.len(), 1, "the state change survives: {changes:?}");

    let now = Utc.timestamp_millis_opt(1_700_000_100_250).unwrap();
    store
        .record_checkin("a-token-hash", CheckInKind::Ok, None, now)
        .await
        .unwrap();
    assert_eq!(
        store.checkin("a-token-hash").await.unwrap(),
        Some(CheckInRow {
            first_seen: now,
            last_ok: Some(now),
            last_fail: None,
            fail_reason: None,
        })
    );
}
