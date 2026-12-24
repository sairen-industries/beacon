//! Same-second rows must still come back newest-first.
//!
//! Rationale: `at` is stored as whole seconds. `SqliteStore::history` and
//! `SqliteStore::signals` previously ordered `at DESC` only, so two rows
//! recorded within the same second came back in index order -- the
//! *opposite* of "newest first" for that tie. `FakeStore` used a stable
//! `sort_by_key(Reverse(at))` over insertion order, which has the identical
//! bug: a stable sort leaves same-key ties in their original (oldest-first)
//! order. Both are fixed by an explicit tiebreak (`, id DESC` in SQL,
//! reversed iteration before the stable sort in the fake).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, Severity, Signal, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{DateTime, Utc};

fn key() -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", "tls")
}

fn probe(at: DateTime<Utc>, days_remaining: f64) -> ProbeResult {
    ProbeResult {
        key: key(),
        at,
        outcome: Outcome::Up { status: 0 },
        latency: Some(Duration::from_millis(10)),
        samples: vec![("days_remaining".into(), days_remaining)],
    }
}

fn sqlite() -> (tempfile::TempDir, Arc<dyn Store>) {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    (dir, store)
}

/// Records two history probes for the SAME `at` (identical `DateTime`, down
/// to the second) and asserts the second-recorded one comes back first.
async fn assert_history_same_second_ties_newest_first(store: Arc<dyn Store>) {
    // Truncated to whole seconds, matching how SqliteStore actually stores
    // `at` -- otherwise sub-second precision differences would let both
    // implementations "pass" for the wrong reason.
    let at = Utc::now()
        .date_naive()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_utc();

    store.record(&probe(at, 40.0)).await.unwrap();
    store.record(&probe(at, 11.0)).await.unwrap();

    let rows = store.history(&key(), 10, None).await.unwrap();
    assert_eq!(rows.len(), 2, "both same-second probes must be returned");
    assert_eq!(
        rows[0].samples,
        vec![("days_remaining".to_string(), 11.0)],
        "the second-recorded row (11.0) must come first, not the first-recorded (40.0); got {:?}",
        rows.iter().map(|r| &r.samples).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn sqlite_history_orders_same_second_rows_newest_first() {
    let (_dir, store) = sqlite();
    assert_history_same_second_ties_newest_first(store).await;
}

#[tokio::test]
async fn fake_history_orders_same_second_rows_newest_first() {
    assert_history_same_second_ties_newest_first(Arc::new(FakeStore::new())).await;
}

/// Both signals are recorded at the same instant (the caller passes the
/// time, stored as whole seconds), so they share a second. They come from
/// two analysts: one analyst's same-second repeat extends its episode rather
/// than adding a row, so two same-second rows only arise from two analysts.
#[tokio::test]
async fn sqlite_signals_orders_same_second_rows_newest_first() {
    let (_dir, store) = sqlite();
    let at = Utc::now();

    store
        .record_signal(
            &key().target,
            &key().plugin,
            &Signal {
                analyst_id: "baseline".into(),
                severity: Severity::Info,
                summary: "first".into(),
                detail: None,
            },
            at,
        )
        .await
        .unwrap();
    store
        .record_signal(
            &key().target,
            &key().plugin,
            &Signal {
                analyst_id: "other".into(),
                severity: Severity::Info,
                summary: "second".into(),
                detail: None,
            },
            at,
        )
        .await
        .unwrap();

    let rows = store.signals(&key().target, 10).await.unwrap();
    assert!(rows.len() >= 2, "both signals must be returned");
    let (first, second) = (
        rows.iter().position(|r| r.summary == "first"),
        rows.iter().position(|r| r.summary == "second"),
    );
    if let (Some(at_first), Some(at_second)) = (first, second) {
        // Both were recorded with the same `at` (see the doc comment
        // above), so they share a second and the `id DESC` tiebreak is what
        // orders them.
        let same_second = rows[at_first].first_at == rows[at_second].first_at;
        if same_second {
            assert!(
                at_second < at_first,
                "the second-recorded signal must come first when both share the same second"
            );
        }
    }
}
