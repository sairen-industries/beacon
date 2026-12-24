//! A v1 database opened by this build migrates to v2 with every row, sample
//! and state intact, and a wrong-shaped table is refused, never silently used.
//!
//! Rationale: v1 -> v2 is the first rung that moves data. It rebuilds
//! `probe_results` to widen the outcome CHECK, and a rebuild done with
//! foreign keys enforced would cascade-delete every stored sample. Row 1.6:
//! `CREATE TABLE IF NOT EXISTS` used to no-op silently against a leftover
//! wrong-shaped table.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::migrate::{CURRENT_VERSION, SCHEMA_V1};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::Utc;
use rusqlite::Connection;

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "tls")
}

/// A v1 database with one probe (two samples) and one state row, as a v1
/// build left it.
fn v1_database(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(SCHEMA_V1).unwrap();
    conn.execute_batch(
        "INSERT INTO probe_results (id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms)
             VALUES (41, 'shop', 'web-vitals', 'tls', 1700000000, 'up', 0, NULL, NULL);
         INSERT INTO probe_samples (probe_id, name, value) VALUES (41, 'days_remaining', 11.0);
         INSERT INTO probe_samples (probe_id, name, value) VALUES (41, 'chain_length', 3.0);
         INSERT INTO target_state (target_id, plugin_id, metric_id, state, since, consecutive_failures,
                                   consecutive_successes, consecutive_latency_samples)
             VALUES ('shop', 'web-vitals', 'tls', 'up', 1700000000, 0, 4, 0);",
    )
    .unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
}

#[tokio::test]
async fn a_v1_database_migrates_with_rows_samples_and_state_intact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.db");
    v1_database(&path);

    let store = SqliteStore::open(&path).unwrap();

    let version: i64 = Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_VERSION);
    assert_eq!(
        store.count_results(&key()).await.unwrap(),
        1,
        "the probe row survives"
    );
    assert_eq!(
        store.count_samples().await.unwrap(),
        2,
        "its samples survive the rebuild"
    );
    assert!(
        store.foreign_keys_enabled().await.unwrap(),
        "enforcement is back on after migrating"
    );

    let state = store.load_state(&key()).await.unwrap();
    assert_eq!(state.consecutive_successes, 4, "state survives");
    assert_eq!(state.consecutive_unmeasured, 0);
    assert_eq!(state.fault_since, None);

    let id = store
        .record(&ProbeResult {
            key: key(),
            at: Utc::now(),
            outcome: Outcome::Unmeasured {
                reason: "could not load the platform trust store".into(),
            },
            latency: None,
            samples: Vec::new(),
        })
        .await
        .expect("an unmeasured result can be recorded after migrating");
    assert!(
        id > 41,
        "ids keep counting past the migrated rows, got {id}"
    );

    let removed = store.prune(Duration::ZERO).await.unwrap();
    assert!(removed >= 1);
    assert_eq!(
        store.count_samples().await.unwrap(),
        0,
        "pruning still cascades to samples"
    );
}

#[test]
fn a_wrong_shaped_table_at_v1_is_refused_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch("ALTER TABLE target_state DROP COLUMN consecutive_latency_samples;")
            .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }

    let err = SqliteStore::open(&path)
        .err()
        .expect("a wrong-shaped table must fail open");
    let message = err.to_string();
    assert!(
        message.contains("target_state"),
        "the error names the table: {message}"
    );
    assert!(
        message.contains("consecutive_latency_samples"),
        "and the missing column: {message}"
    );
}

/// v0 drops every v1-owned table before `SCHEMA_V1` runs, so the only
/// leftover that can reach a `CREATE` is one the drop does not name. With no
/// `IF NOT EXISTS`, that `CREATE` must fail loudly rather than adopt it.
#[test]
fn a_wrong_shaped_leftover_table_at_v0_is_refused_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-v0.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE probe_results_v2 (junk TEXT);")
            .unwrap();
        conn.pragma_update(None, "user_version", 0).unwrap();
    }

    let err = SqliteStore::open(&path)
        .err()
        .expect("a leftover table the v0 drop does not cover must fail open");
    let message = err.to_string();
    assert!(
        message.contains("probe_results_v2"),
        "the error names the leftover table: {message}"
    );
}
