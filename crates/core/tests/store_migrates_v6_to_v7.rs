//! A v6 database migrates to v7 with an empty `heartbeat` table and its
//! silences and state rows kept.
//!
//! Rationale (row 7.5): the readiness ping writes a heartbeat row, so every
//! existing database must gain the table on its next open without losing
//! anything.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{TimeZone, Utc};
use rusqlite::Connection;

#[tokio::test]
async fn a_v6_database_opens_at_v7_with_no_heartbeat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v6.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(MIGRATE_V3_TO_V4).unwrap();
        conn.execute_batch(MIGRATE_V4_TO_V5).unwrap();
        conn.execute_batch(MIGRATE_V5_TO_V6).unwrap();
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);
             INSERT INTO silences (id, target_id, starts_at, ends_at, reason, created_at)
                 VALUES (1, 'shop', 1700000000, 4000000000, 'deploy', 1700000000);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 6).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM heartbeat", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);

    let now = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
    let silences = store.silences(now).await.unwrap();
    assert_eq!(silences.len(), 1, "the silence survives");
    assert_eq!(silences[0].id, 1);
    assert_eq!(silences[0].target, Some(TargetId("shop".into())));
    assert_eq!(silences[0].reason.as_deref(), Some("deploy"));

    let key = TargetKey::new(TargetId("shop".into()), "p", "m");
    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Down);
    assert_eq!(state.consecutive_failures, 3);
}
