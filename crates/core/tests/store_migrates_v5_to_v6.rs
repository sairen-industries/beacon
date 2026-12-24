//! A v5 database migrates to v6 with an empty `silences` table and its
//! state rows kept.
//!
//! Rationale (row 5.4): silences live in the store, so every existing
//! database must gain the table on its next open without losing anything.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::Utc;
use rusqlite::Connection;

#[tokio::test]
async fn a_v5_database_opens_at_v6_with_no_silences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v5.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(MIGRATE_V3_TO_V4).unwrap();
        conn.execute_batch(MIGRATE_V4_TO_V5).unwrap();
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 5).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM silences", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(store.silences(Utc::now()).await.unwrap(), vec![]);

    let key = TargetKey::new(TargetId("shop".into()), "p", "m");
    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Down);
    assert_eq!(state.consecutive_failures, 3);
}
