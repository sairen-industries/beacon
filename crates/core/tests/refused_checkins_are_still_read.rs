//! A check-in the database refused is still read back while BEACON runs.
//!
//! Rationale: while the database cannot be written, `/ping` answers 503
//! and the check-in is not stored. The heartbeat metric reads check-ins
//! through `Store::checkin`, so if the refused one is forgotten the job
//! reads Down, "no check-in for ...", once `period + grace` passes, and
//! the failure count held in memory (`held::HeldStates`) carries that to a
//! Down alarm for a job that did check in. That reports BEACON's own fault
//! as an outage. `SqliteStore` holds each refused check-in in memory and
//! lays it over the row; these tests drive a real store whose writer
//! refuses writes (`PRAGMA query_only`), as a read-only filesystem does.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::HeartbeatToken;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{CheckInKind, CheckInRow, Store};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};

/// The store key of a fixed token.
fn hash() -> String {
    HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA")
        .unwrap()
        .hash()
}

/// A fixed time in 2023, `ms` milliseconds on.
fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(1_700_000_000_000 + ms).unwrap()
}

fn open() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    (dir, store)
}

async fn refused(store: &SqliteStore, kind: CheckInKind, reason: Option<&str>, at: DateTime<Utc>) {
    assert!(
        store
            .record_checkin(&hash(), kind, reason, at)
            .await
            .is_err(),
        "an unwritable store accepted a check-in"
    );
}

async fn stored(store: &SqliteStore, kind: CheckInKind, reason: Option<&str>, at: DateTime<Utc>) {
    store
        .record_checkin(&hash(), kind, reason, at)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_refused_ok_with_no_row_reads_back_at_the_stored_precision() {
    let (_dir, store) = open();
    store.make_writer_read_only_for_test().await;

    // Sub-millisecond digits the `checkins` table would not keep.
    refused(
        &store,
        CheckInKind::Ok,
        None,
        at(5_000) + TimeDelta::microseconds(789),
    )
    .await;

    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(5_000),
            last_ok: Some(at(5_000)),
            last_fail: None,
            fail_reason: None,
        }),
        "a refused check-in was forgotten"
    );
}

#[tokio::test]
async fn a_refused_ok_is_laid_over_the_stored_row() {
    let (_dir, store) = open();
    stored(&store, CheckInKind::Ok, None, at(0)).await;
    store.make_writer_read_only_for_test().await;

    refused(&store, CheckInKind::Ok, None, at(5_000)).await;

    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(0),
            last_ok: Some(at(5_000)),
            last_fail: None,
            fail_reason: None,
        }),
        "the stored check-in hid the newer refused one"
    );
}

#[tokio::test]
async fn a_held_ok_older_than_a_later_stored_one_does_not_win() {
    let (_dir, store) = open();
    stored(&store, CheckInKind::Ok, None, at(0)).await;
    store.make_writer_read_only_for_test().await;
    refused(&store, CheckInKind::Ok, None, at(5_000)).await;
    store.make_writer_writable_for_test().await;
    stored(&store, CheckInKind::Ok, None, at(9_000)).await;

    let row = store.checkin(&hash()).await.unwrap().unwrap();
    assert_eq!(
        row.last_ok,
        Some(at(9_000)),
        "an older held check-in beat a newer stored one"
    );
    assert_eq!(row.first_seen, at(0));
}

#[tokio::test]
async fn a_held_fail_carries_its_reason() {
    let (_dir, store) = open();
    stored(&store, CheckInKind::Ok, None, at(0)).await;
    stored(&store, CheckInKind::Fail, Some("old reason"), at(1_000)).await;
    store.make_writer_read_only_for_test().await;

    refused(&store, CheckInKind::Fail, Some("disk full"), at(5_000)).await;

    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(0),
            last_ok: Some(at(0)),
            last_fail: Some(at(5_000)),
            fail_reason: Some("disk full".into()),
        }),
        "a refused failure report was forgotten, or lost its reason"
    );
}

#[tokio::test]
async fn a_later_stored_fail_keeps_its_own_reason() {
    let (_dir, store) = open();
    store.make_writer_read_only_for_test().await;
    refused(&store, CheckInKind::Fail, Some("held reason"), at(1_000)).await;
    store.make_writer_writable_for_test().await;
    stored(&store, CheckInKind::Fail, None, at(5_000)).await;

    let row = store.checkin(&hash()).await.unwrap().unwrap();
    assert_eq!(
        (row.last_fail, row.fail_reason),
        (Some(at(5_000)), None),
        "the held failure's reason leaked onto a newer stored failure"
    );
    assert_eq!(
        row.first_seen,
        at(5_000),
        "the row's first_seen is the row's own"
    );
}

#[tokio::test]
async fn a_healthy_stores_checkin_is_exactly_the_row() {
    let (dir, store) = open();
    stored(&store, CheckInKind::Ok, None, at(0)).await;
    stored(&store, CheckInKind::Fail, Some("disk full"), at(2_000)).await;

    // A row written behind the store's back is what `checkin` returns.
    let conn = rusqlite::Connection::open(dir.path().join("beacon.db")).unwrap();
    conn.execute(
        "UPDATE checkins SET first_seen = ?1, last_ok_ms = ?2, last_fail_ms = NULL,
                fail_reason = NULL",
        rusqlite::params![at(-1_000).timestamp_millis(), at(7_000).timestamp_millis()],
    )
    .unwrap();

    assert_eq!(
        store.checkin(&hash()).await.unwrap(),
        Some(CheckInRow {
            first_seen: at(-1_000),
            last_ok: Some(at(7_000)),
            last_fail: None,
            fail_reason: None,
        }),
        "a healthy store answered other than its row"
    );
    assert_eq!(store.checkin("no-such-token").await.unwrap(), None);
}
