//! A v4 database migrates to v5 with its state rows kept and no downtime
//! timestamps, and the new timestamps round-trip through the store.
//!
//! Rationale (row 5.2): a key migrated mid-outage must load cleanly with
//! both streak fields empty, so its recovery can fall back to `since`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey, TargetState};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, SCHEMA_V1,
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

#[tokio::test]
async fn a_v4_state_row_migrates_with_no_streaks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(MIGRATE_V2_TO_V3).unwrap();
        conn.execute_batch(MIGRATE_V3_TO_V4).unwrap();
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    let version: i64 = Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    let state = store.load_state(&key()).await.unwrap();
    assert_eq!(state.state, HealthState::Down);
    assert_eq!(state.since, at(0));
    assert_eq!(state.consecutive_failures, 3);
    assert_eq!(state.streak_since, None);
    assert_eq!(state.outage_since, None);
}

#[tokio::test]
async fn streaks_round_trip_through_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let mut state = TargetState::unknown(at(0));
    state.streak_since = Some(at(10));
    state.outage_since = Some(at(5));
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);
}
