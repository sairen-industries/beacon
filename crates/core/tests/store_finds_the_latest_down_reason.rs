//! The store answers "why was this key last down?" from its stored probes,
//! in `SqliteStore` and `FakeStore` alike.
//!
//! Rationale: an undelivered Down alarm is retried while probes are
//! unmeasured, and the retry must still say why the site went down (the
//! user's ruling on whole-branch finding 8). The unmeasured probe itself
//! carries no Down reason, so the reason comes from the newest stored Down
//! probe for that key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::domain::{DownReason, Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{TimeZone, Utc};

fn key(metric: &str) -> TargetKey {
    TargetKey::new(TargetId("shop".into()), "web-vitals", metric)
}

fn result(key: TargetKey, at: i64, outcome: Outcome) -> ProbeResult {
    ProbeResult {
        key,
        at: Utc.timestamp_opt(1_700_000_000 + at, 0).unwrap(),
        outcome,
        latency: None,
        samples: Vec::new(),
    }
}

fn down(reason: DownReason) -> Outcome {
    Outcome::Down { reason }
}

async fn assert_finds_the_latest_down_reason(store: Arc<dyn Store>) {
    let tls = key("tls");
    assert_eq!(store.latest_down_reason(&tls).await.unwrap(), None);

    for probe in [
        result(tls.clone(), 0, down(DownReason::Dns)),
        // Same second: the later insert is the newer probe.
        result(tls.clone(), 30, down(DownReason::ConnectRefused)),
        result(tls.clone(), 30, down(DownReason::Tls("bad chain".into()))),
        result(tls.clone(), 60, Outcome::Up { status: 200 }),
        result(
            tls.clone(),
            90,
            Outcome::Unmeasured {
                reason: "could not load the platform trust store".into(),
            },
        ),
        // Another metric's Down never answers for this one.
        result(key("uptime"), 120, down(DownReason::BadStatus(503))),
    ] {
        store.record(&probe).await.unwrap();
    }

    assert_eq!(
        store.latest_down_reason(&tls).await.unwrap(),
        Some(DownReason::Tls("bad chain".into())),
        "newest Down row, skipping later non-Down rows"
    );
    assert_eq!(
        store.latest_down_reason(&key("uptime")).await.unwrap(),
        Some(DownReason::BadStatus(503))
    );
    assert_eq!(
        store.latest_down_reason(&key("cls")).await.unwrap(),
        None,
        "a key with no stored Down probe has no reason"
    );
}

#[tokio::test]
async fn sqlite_finds_the_latest_down_reason() {
    let dir = tempfile::tempdir().unwrap();
    assert_finds_the_latest_down_reason(Arc::new(
        SqliteStore::open(&dir.path().join("s.db")).unwrap(),
    ))
    .await;
}

#[tokio::test]
async fn the_fake_store_finds_the_same() {
    assert_finds_the_latest_down_reason(Arc::new(FakeStore::new())).await;
}
