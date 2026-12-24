//! A v3 database migrates to v4 with every signal kept as a one-observation
//! episode, and gains the analyst_state table.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::TargetId;
use beacon_core::store::migrate::{CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, SCHEMA_V1};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use rusqlite::Connection;

#[tokio::test]
async fn a_v3_database_keeps_its_signals_as_single_observation_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v3.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(
            "INSERT INTO signals (target_id, plugin_id, analyst_id, at, severity, summary, detail)
                 VALUES ('shop', 'p', 'a', 1700000000, 'info', 'old', NULL);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        CURRENT_VERSION
    );
    let rows = store.signals(&TargetId("shop".into()), 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].count, rows[0].first_at, rows[0].last_at),
        (1, rows[0].first_at, rows[0].first_at)
    );
    assert_eq!(rows[0].first_at.timestamp(), 1_700_000_000);
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='analyst_state'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1, "v4 adds analyst_state");
}
