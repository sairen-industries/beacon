//! An unmeasured result and a BEACON fault's state fields round-trip through
//! the store, in `SqliteStore` and `FakeStore` alike.
//!
//! Rationale: API tests run against `FakeStore`, so it must answer exactly as
//! production does or those tests prove nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, TargetId, TargetKey, TargetState,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{TimeZone, Utc};

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "tls")
}

fn result(at: i64, outcome: Outcome) -> ProbeResult {
    ProbeResult {
        key: key(),
        at: Utc.timestamp_opt(at, 0).unwrap(),
        outcome,
        latency: None,
        samples: Vec::new(),
    }
}

async fn assert_round_trips(store: Arc<dyn Store>) {
    store
        .record(&result(
            1_700_000_000,
            Outcome::Down {
                reason: DownReason::Dns,
            },
        ))
        .await
        .unwrap();
    store
        .record(&result(
            1_700_000_030,
            Outcome::Unmeasured {
                reason: "could not build the HTTP client: x".into(),
            },
        ))
        .await
        .unwrap();

    let history = store.history(&key(), 10, None).await.unwrap();
    assert_eq!(history[0].outcome, "unmeasured");
    assert_eq!(history[0].status, None);
    assert_eq!(
        history[0].reason.as_deref(),
        Some("could not build the HTTP client: x")
    );
    assert_eq!(history[1].outcome, "down");
    assert!(
        history[1]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("Dns"),
        "{:?}",
        history[1].reason
    );

    let mut state = TargetState::unknown(Utc.timestamp_opt(1_700_000_000, 0).unwrap());
    state.state = HealthState::Up;
    state.consecutive_unmeasured = 4;
    state.fault_since = Some(Utc.timestamp_opt(1_700_000_060, 0).unwrap());
    state.last_fault_alert_at = Some(Utc.timestamp_opt(1_700_000_061, 0).unwrap());
    state.last_fault_attempt_at = Some(Utc.timestamp_opt(1_700_000_062, 0).unwrap());
    store.save_state(&key(), &state).await.unwrap();
    assert_eq!(store.load_state(&key()).await.unwrap(), state);
}

#[tokio::test]
async fn sqlite_round_trips_unmeasured_results_and_fault_state() {
    let dir = tempfile::tempdir().unwrap();
    assert_round_trips(Arc::new(
        SqliteStore::open(&dir.path().join("s.db")).unwrap(),
    ))
    .await;
}

#[tokio::test]
async fn the_fake_store_answers_the_same() {
    assert_round_trips(Arc::new(FakeStore::new())).await;
}
