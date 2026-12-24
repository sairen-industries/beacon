//! Two metrics watching one target must not share a state row.
//!
//! Rationale: this is the silent-corruption failure. Sharing a row lets each
//! metric overwrite the other's verdict, so both flap and the customer gets an
//! alert storm that looks like everything is broken.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use beacon_core::domain::{
    HealthState, Outcome, ProbeResult, Severity, Signal, TargetId, TargetKey, TargetState,
};
use beacon_core::store::{sqlite::SqliteStore, Store};
use chrono::Utc;

fn key(metric: &str) -> TargetKey {
    TargetKey::new(TargetId("example".into()), "web-vitals", metric)
}

#[tokio::test]
async fn two_metrics_on_one_target_keep_independent_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();
    let now = Utc::now();

    let mut up = TargetState::unknown(now);
    up.state = HealthState::Up;
    store.save_state(&key("uptime"), &up).await.unwrap();

    let mut tls = TargetState::unknown(now);
    tls.state = HealthState::Down;
    store.save_state(&key("tls"), &tls).await.unwrap();

    // The whole point: writing tls must not have clobbered uptime.
    assert_eq!(
        store.load_state(&key("uptime")).await.unwrap().state,
        HealthState::Up
    );
    assert_eq!(
        store.load_state(&key("tls")).await.unwrap().state,
        HealthState::Down
    );
}

#[tokio::test]
async fn samples_are_stored_against_their_probe() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();

    let result = ProbeResult {
        key: key("tls"),
        at: Utc::now(),
        outcome: Outcome::Degraded {
            status: 200,
            reason: None,
        },
        latency: Some(Duration::from_millis(120)),
        samples: vec![("days_remaining".into(), 11.0)],
    };
    store.record(&result).await.unwrap();

    let history = store.history(&key("tls"), 10, None).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].samples,
        vec![("days_remaining".to_string(), 11.0)]
    );
}

#[tokio::test]
async fn signals_are_stored_and_never_confused_with_verdicts() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();

    let signal = Signal {
        analyst_id: "baseline".into(),
        severity: Severity::Warning,
        summary: "latency drifting".into(),
        detail: None,
    };
    let k = key("uptime");
    store
        .record_signal(&k.target, &k.plugin, &signal, Utc::now())
        .await
        .unwrap();

    let got = store
        .signals(&TargetId("example".into()), 10)
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].summary, "latency drifting");

    // A signal must not appear as a health state anywhere.
    assert_eq!(
        store.load_state(&key("uptime")).await.unwrap().state,
        HealthState::Unknown
    );
}

#[tokio::test]
async fn pruning_a_probe_cascades_to_delete_its_samples() {
    // The ruling for this task: `prune` relies on `ON DELETE CASCADE` from
    // `probe_samples` to `probe_results`, and SQLite does not enforce foreign
    // keys unless `PRAGMA foreign_keys=ON` is set per-connection. Without it
    // the cascade silently does nothing and samples leak forever. This test
    // asserts the samples themselves are gone, not merely that the probe row
    // is gone — that is the only way to prove the cascade actually fired.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();

    // Assert the pragma itself, not just its downstream effect: SQLite's
    // default for `foreign_keys` varies by build, so a passing cascade below
    // is not on its own proof that `open` set it.
    assert!(
        store.foreign_keys_enabled().await.unwrap(),
        "SqliteStore::open must set PRAGMA foreign_keys=ON per-connection"
    );

    let old = ProbeResult {
        key: key("tls"),
        at: Utc::now() - chrono::Duration::days(30),
        outcome: Outcome::Degraded {
            status: 200,
            reason: None,
        },
        latency: Some(Duration::from_millis(120)),
        samples: vec![("days_remaining".into(), 11.0)],
    };
    store.record(&old).await.unwrap();

    let recent = ProbeResult {
        key: key("tls"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(20)),
        samples: vec![("days_remaining".into(), 10.0)],
    };
    store.record(&recent).await.unwrap();

    assert_eq!(
        store.count_samples().await.unwrap(),
        2,
        "both probes' samples exist before pruning"
    );

    let removed = store.prune(Duration::from_secs(3600)).await.unwrap();
    assert_eq!(removed, 1, "only the 30-day-old probe should be pruned");

    let remaining = store.history(&key("tls"), 10, None).await.unwrap();
    assert_eq!(remaining.len(), 1, "the recent probe survives");

    // The load-bearing assertion: the pruned probe's samples must be gone
    // from probe_samples too, not merely orphaned there forever.
    assert_eq!(
        store.count_samples().await.unwrap(),
        1,
        "the pruned probe's samples must be cascade-deleted, not leaked"
    );
}

#[tokio::test]
async fn an_unrepresentable_retention_window_keeps_data_instead_of_deleting_it() {
    // Regression for a review finding: `prune`'s cutoff used to fall back to
    // `chrono::Duration::zero()` when `Duration::from_std(keep)` failed,
    // which makes cutoff = now — the opposite of what "keep" means, so an
    // enormous (unrepresentable) retention window deleted *everything*
    // instead of nothing. `std::time::Duration::MAX` is far wider than
    // `chrono::Duration` can represent, so this reliably exercises the
    // fallback path.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("b.db")).unwrap();

    let result = ProbeResult {
        key: key("tls"),
        at: Utc::now() - chrono::Duration::days(3650), // 10 years old
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(10)),
        samples: vec![("days_remaining".into(), 1.0)],
    };
    store.record(&result).await.unwrap();

    let removed = store.prune(Duration::MAX).await.unwrap();

    assert_eq!(
        removed, 0,
        "an unrepresentable retention window must keep data, not delete it"
    );
    let remaining = store.history(&key("tls"), 10, None).await.unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "the probe must survive an unrepresentable retention window"
    );
}

#[tokio::test]
async fn a_v0_prototype_database_is_discarded_and_recreated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");

    // Build a v0-shaped database: user_version 0, old single-column key.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE target_state (target_id TEXT PRIMARY KEY, state TEXT NOT NULL);
             INSERT INTO target_state VALUES ('old', 'up');",
        )
        .unwrap();
    }

    // Opening must not fail, and must leave a working v1 database.
    let store = SqliteStore::open(&path).unwrap();
    store
        .save_state(&key("uptime"), &TargetState::unknown(Utc::now()))
        .await
        .unwrap();
    assert_eq!(
        store.load_state(&key("uptime")).await.unwrap().state,
        HealthState::Unknown
    );
}

#[tokio::test]
async fn a_v0_probe_results_table_is_discarded_even_without_a_v0_target_state_table() {
    // Regression for a review finding: `has_v0_tables` (now removed) gated
    // discard on `target_state` alone. A database with a v0-shaped
    // `probe_results` but NO `target_state` skipped the DROP block entirely,
    // so `SCHEMA_V1`'s `CREATE TABLE IF NOT EXISTS probe_results` silently
    // no-opped against the wrong-shaped table. The fix drops every v1-owned
    // table unconditionally whenever `user_version` is 0, regardless of which
    // v0 tables happen to exist. This test omits `target_state` on purpose —
    // the sibling test above creates it, which is the path that already
    // worked.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old_probes_only.db");

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE probe_results (target_id TEXT NOT NULL, at INTEGER NOT NULL, outcome TEXT NOT NULL);
             INSERT INTO probe_results VALUES ('old', 0, 'up');",
        )
        .unwrap();
    }

    // Opening must succeed and leave a working, composite-key v1 database.
    let store = SqliteStore::open(&path).unwrap();

    let result = ProbeResult {
        key: key("uptime"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(5)),
        samples: Vec::new(),
    };
    store.record(&result).await.unwrap();

    let history = store.history(&key("uptime"), 10, None).await.unwrap();
    assert_eq!(
        history.len(),
        1,
        "the v1 schema must be usable after discarding v0's probe_results"
    );
}
