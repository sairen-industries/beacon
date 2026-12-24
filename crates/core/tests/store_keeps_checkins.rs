//! The store keeps heartbeat check-ins: both kinds, to the millisecond,
//! with a first-seen time that never moves, across restarts and prunes.
//!
//! Rationale (spec §5): the heartbeat metric judges these facts, so a lost
//! row or a moved `first_seen` sends a never-called target back to
//! "waiting", and whole seconds cannot order a `/fail` and a retry's OK
//! sent within one second.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::HeartbeatToken;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{CheckInKind, CheckInRow, Store};
use chrono::{DateTime, TimeZone, Utc};

/// The store key of a fixed token.
fn hash() -> String {
    HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA")
        .unwrap()
        .hash()
}

/// A fixed time in 2023, `ms` milliseconds on, so any retention cutoff
/// lies after it.
fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(1_700_000_000_000 + ms).unwrap()
}

fn open() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    (dir, store)
}

#[tokio::test]
async fn an_ok_then_a_fail_are_both_kept_with_first_seen_unchanged() {
    let (_dir, store) = open();

    store
        .record_checkin(&hash(), CheckInKind::Ok, None, at(0))
        .await
        .unwrap();
    store
        .record_checkin(&hash(), CheckInKind::Fail, Some("disk full"), at(5_000))
        .await
        .unwrap();

    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(0),
            last_ok: Some(at(0)),
            last_fail: Some(at(5_000)),
            fail_reason: Some("disk full".into()),
        })
    );
}

#[tokio::test]
async fn checkin_times_keep_milliseconds() {
    let (_dir, store) = open();

    store
        .record_checkin(&hash(), CheckInKind::Fail, None, at(100))
        .await
        .unwrap();
    store
        .record_checkin(&hash(), CheckInKind::Ok, None, at(400))
        .await
        .unwrap();

    let row = store.checkin(&hash()).await.unwrap().expect("a row");
    let fail = row.last_fail.expect("a fail");
    let ok = row.last_ok.expect("an ok");
    assert_eq!(fail, at(100));
    assert_eq!(ok, at(400));
    assert_eq!((ok - fail).num_milliseconds(), 300);
}

#[tokio::test]
async fn note_first_seen_is_idempotent() {
    let (_dir, store) = open();

    let first = store.note_first_seen(&hash(), at(0)).await.unwrap();
    let second = store.note_first_seen(&hash(), at(60_000)).await.unwrap();

    assert_eq!(first, at(0));
    assert_eq!(second, at(0), "a later call returns the first time");
    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(0),
            last_ok: None,
            last_fail: None,
            fail_reason: None,
        })
    );
}

#[tokio::test]
async fn a_fail_without_a_reason_clears_the_old_reason() {
    let (_dir, store) = open();

    store
        .record_checkin(&hash(), CheckInKind::Fail, Some("disk full"), at(0))
        .await
        .unwrap();
    let row = store.checkin(&hash()).await.unwrap().expect("a row");
    assert_eq!(row.fail_reason.as_deref(), Some("disk full"));

    store
        .record_checkin(&hash(), CheckInKind::Fail, None, at(1_000))
        .await
        .unwrap();

    let row = store.checkin(&hash()).await.unwrap().expect("a row");
    assert_eq!(row.last_fail, Some(at(1_000)));
    assert_eq!(row.fail_reason, None, "the old reason is not carried over");
}

#[tokio::test]
async fn prune_leaves_checkins_alone() {
    let (_dir, store) = open();
    store
        .record_checkin(&hash(), CheckInKind::Ok, None, at(0))
        .await
        .unwrap();

    store.prune(Duration::ZERO).await.unwrap();

    let row = store.checkin(&hash()).await.unwrap();
    assert!(
        row.as_ref().is_some_and(|r| r.first_seen == at(0)),
        "the check-in row survives a prune: {row:?}"
    );
}

#[tokio::test]
async fn checkins_survive_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        store
            .record_checkin(&hash(), CheckInKind::Ok, None, at(250))
            .await
            .unwrap();
    }

    let reopened = SqliteStore::open(&path).unwrap();

    assert_eq!(
        reopened.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(250),
            last_ok: Some(at(250)),
            last_fail: None,
            fail_reason: None,
        })
    );
}
