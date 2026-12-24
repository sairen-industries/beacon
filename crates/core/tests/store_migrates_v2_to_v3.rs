//! A v2 database migrates to v3 intact, and a skipped probe can be stored.
//!
//! Rationale: v3 widens the outcome CHECK again, which means another rebuild
//! of `probe_results`. Slice 1's rung showed the one way it can go wrong:
//! foreign keys enforced during the rebuild cascade-delete every sample.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::migrate::{CURRENT_VERSION, MIGRATE_V1_TO_V2, SCHEMA_V1};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::Utc;
use rusqlite::Connection;

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "perf")
}

#[tokio::test]
async fn a_v2_database_migrates_intact_and_stores_skipped_probes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(MIGRATE_V1_TO_V2).unwrap();
        conn.execute_batch(
            "INSERT INTO probe_results (id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms)
                 VALUES (7, 'shop', 'web-vitals', 'perf', 1700000000, 'unmeasured', NULL, 'x', NULL);
             INSERT INTO probe_samples (probe_id, name, value) VALUES (7, 'ttfb_ms', 12.0);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
    }

    let store = SqliteStore::open(&path).unwrap();
    let version: i64 = Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    // Through v3 and on to whatever this build's schema is, as
    // `store_migrates_v1_to_v2` asserts.
    assert_eq!(version, CURRENT_VERSION);
    assert_eq!(store.count_results(&key()).await.unwrap(), 1);
    assert_eq!(
        store.count_samples().await.unwrap(),
        1,
        "samples survive the rebuild"
    );

    store
        .record(&ProbeResult {
            key: key(),
            at: Utc::now(),
            outcome: Outcome::Skipped {
                reason: "no response: connection refused".into(),
            },
            latency: None,
            samples: Vec::new(),
        })
        .await
        .expect("a skipped probe can be stored");
    let history = store.history(&key(), 1, None).await.unwrap();
    assert_eq!(history[0].outcome, "skipped");
    assert_eq!(
        history[0].reason.as_deref(),
        Some("no response: connection refused")
    );

    store.prune(Duration::ZERO).await.unwrap();
    assert_eq!(
        store.count_samples().await.unwrap(),
        0,
        "the cascade still works"
    );
}
