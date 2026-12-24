//! A v9 database migrates to v10 with the cause verifier's three tables,
//! empty, and its other rows kept.
//!
//! Rationale (cause verifier spec, plan Task 6): change events, diagnoses
//! and diagnosis groups are new tables on the one v9 -> v10 rung. Every
//! existing database must gain them on its next open without losing a
//! state, a state change, a silence or a check-in, and the `(source, link)`
//! uniqueness that stores a task once must hold in the table itself.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{HealthState, TargetId, TargetKey};
use beacon_core::store::migrate::{
    CURRENT_VERSION, MIGRATE_V1_TO_V2, MIGRATE_V2_TO_V3, MIGRATE_V3_TO_V4, MIGRATE_V4_TO_V5,
    MIGRATE_V5_TO_V6, MIGRATE_V6_TO_V7, MIGRATE_V7_TO_V8, MIGRATE_V8_TO_V9, SCHEMA_V1,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{TimeZone, Utc};
use rusqlite::Connection;

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .unwrap();
    stmt.query_map([table], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn a_v9_database_gains_the_three_tables_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v9.db");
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
        ] {
            conn.execute_batch(rung).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO target_state (target_id, plugin_id, metric_id, state, since,
                                       consecutive_failures, consecutive_successes)
                 VALUES ('shop', 'p', 'm', 'down', 1700000000, 3, 0);
             INSERT INTO state_changes (target_id, plugin_id, metric_id, at, kind,
                                        from_state, to_state)
                 VALUES ('shop', 'p', 'm', 1700000000, 'state', 'up', 'down');
             INSERT INTO silences (target_id, starts_at, ends_at, reason, created_at)
                 VALUES ('shop', 1700000000, 1700003600, 'deploy', 1700000000);
             INSERT INTO checkins (token_hash, first_seen, last_ok_ms)
                 VALUES ('a-token-hash', 1700000000000, 1700000000000);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 9).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    // At least 10, and at this build's version: later rungs (v11, the
    // reminder times) run on the same open, so the database ends at
    // `CURRENT_VERSION`, not at 10. What this test proves is the v10 rung.
    assert!(version >= 10, "version {version}");
    assert_eq!(version, CURRENT_VERSION);

    assert_eq!(
        columns(&conn, "change_events"),
        ["id", "at", "source", "action", "actor", "summary", "link", "scope"]
    );
    assert_eq!(
        columns(&conn, "diagnosis_groups"),
        [
            "id",
            "target_id",
            "cause",
            "explained_by",
            "opened_at",
            "followup_sent_at",
            "answer",
            "answered_by",
            "answered_at",
        ]
    );
    assert_eq!(
        columns(&conn, "diagnoses"),
        [
            "target_id",
            "plugin_id",
            "metric_id",
            "started_at",
            "diagnoser",
            "pending",
            "verdict",
            "group_id",
            "delivered_to",
            "detected_at",
        ]
    );
    for table in ["change_events", "diagnosis_groups", "diagnoses"] {
        assert_eq!(count(&conn, table), 0, "{table} starts empty");
    }
    let index: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type = 'index' AND name = 'change_events_scope_at'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1, "change events are found by scope and time");

    // The table itself stores a (source, link) once.
    let insert = "INSERT OR IGNORE INTO change_events
                      (at, source, action, actor, summary, link, scope)
                  VALUES (1700000000, 'proxmox', 'stop', 'root@pam', 'stop', 'UPID:1', 's')";
    conn.execute(insert, []).unwrap();
    conn.execute(insert, []).unwrap();
    assert_eq!(count(&conn, "change_events"), 1);
    // A diagnosis row's `delivered_to` defaults to no notifier.
    conn.execute(
        "INSERT INTO diagnoses (target_id, plugin_id, metric_id, started_at, diagnoser,
                                pending, detected_at)
             VALUES ('shop', 'p', 'm', 1700000000, 'cause', 1, 1700000090)",
        [],
    )
    .unwrap();
    let delivered: String = conn
        .query_row("SELECT delivered_to FROM diagnoses", [], |r| r.get(0))
        .unwrap();
    assert_eq!(delivered, "[]");

    let key = TargetKey::new(TargetId("shop".into()), "p", "m");
    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Down, "the state row survives");
    let changes = store
        .changes(Utc.timestamp_opt(1_700_000_000, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(changes.len(), 1, "the state change survives: {changes:?}");
    let silences = store
        .silences(Utc.timestamp_opt(1_700_000_100, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(silences.len(), 1, "the silence survives");
    assert!(
        store.checkin("a-token-hash").await.unwrap().is_some(),
        "the check-in survives"
    );
}
