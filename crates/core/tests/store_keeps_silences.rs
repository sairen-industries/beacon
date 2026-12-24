//! The store keeps silences: it lists the active and upcoming ones, finds
//! the one covering a target, ends or cancels them, and prunes old ones.
//!
//! Rationale (row 5.4): a silence decides whether an alarm is held, so the
//! real store and the fake the scheduler tests run on must agree on every
//! boundary. One scenario runs against both.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::TargetId;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{NewSilence, Silence, Store, StoreError};
use beacon_core::testing::FakeStore;
use chrono::{DateTime, TimeZone, Utc};

fn at(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
}

fn shop() -> TargetId {
    TargetId("shop".into())
}

fn other() -> TargetId {
    TargetId("other".into())
}

async fn exercise(store: Arc<dyn Store>) {
    // A target silence 0..100 s, created with a sub-second clock.
    let first = store
        .add_silence(&NewSilence {
            target: Some(shop()),
            starts_at: at(0),
            ends_at: at(100),
            reason: Some("deploy".into()),
            created_at: at(-5) + chrono::Duration::milliseconds(750),
        })
        .await
        .unwrap();
    // An all-targets silence 50..200 s.
    let second = store
        .add_silence(&NewSilence {
            target: None,
            starts_at: at(50),
            ends_at: at(200),
            reason: None,
            created_at: at(-5),
        })
        .await
        .unwrap();

    // Active first, then upcoming, by `starts_at`.
    assert_eq!(
        store.silences(at(10)).await.unwrap(),
        vec![first.clone(), second.clone()],
        "the active silence and the upcoming one, soonest first"
    );
    assert_ne!(first.id, second.id);
    assert_eq!(
        first,
        Silence {
            id: first.id,
            target: Some(shop()),
            starts_at: at(0),
            ends_at: at(100),
            reason: Some("deploy".into()),
            created_at: at(-5),
        },
        "stored as given, with whole-second timestamps"
    );
    assert_eq!(second.target, None);

    // Which silence covers a target when.
    assert_eq!(
        store.active_silence(&shop(), at(10)).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(store.active_silence(&other(), at(10)).await.unwrap(), None);
    assert_eq!(
        store.active_silence(&other(), at(60)).await.unwrap(),
        Some(second.clone()),
        "an all-targets silence covers every target"
    );
    assert_eq!(
        store.active_silence(&shop(), at(60)).await.unwrap(),
        Some(second.clone()),
        "of two covering silences, the one that ends last"
    );
    assert_eq!(
        store.active_silence(&shop(), at(100)).await.unwrap(),
        Some(second.clone()),
        "`ends_at` is exclusive"
    );
    assert_eq!(store.active_silence(&shop(), at(200)).await.unwrap(), None);
    assert_eq!(store.active_silence(&shop(), at(-1)).await.unwrap(), None);

    // Ending an active silence sets its end to now.
    store.end_silence(first.id, at(20)).await.unwrap();
    assert_eq!(store.silences(at(20)).await.unwrap(), vec![second.clone()]);
    assert_eq!(store.active_silence(&shop(), at(20)).await.unwrap(), None);
    let first_ended = Silence {
        ends_at: at(20),
        ..first.clone()
    };
    assert_eq!(
        store.active_silence(&shop(), at(19)).await.unwrap(),
        Some(first_ended.clone())
    );

    // Ending an upcoming silence deletes it: at 0 it would still be listed
    // as upcoming if it had only been ended.
    store.end_silence(second.id, at(20)).await.unwrap();
    assert_eq!(
        store.silences(at(0)).await.unwrap(),
        vec![first_ended],
        "the cancelled silence is gone; the ended one is still active at 0"
    );
    assert_eq!(store.silences(at(20)).await.unwrap(), vec![]);

    // Ended or unknown: not found.
    assert!(matches!(
        store.end_silence(first.id, at(30)).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.end_silence(second.id, at(30)).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.end_silence(999, at(30)).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn the_sqlite_store_keeps_silences() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    exercise(Arc::new(store)).await;
}

#[tokio::test]
async fn the_fake_store_keeps_silences() {
    exercise(Arc::new(FakeStore::new())).await;
}

#[tokio::test]
async fn prune_removes_silences_that_ended_before_the_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let now = Utc::now();
    store
        .add_silence(&NewSilence {
            target: None,
            starts_at: now - chrono::Duration::days(3),
            ends_at: now - chrono::Duration::days(2),
            reason: Some("old".into()),
            created_at: now - chrono::Duration::days(3),
        })
        .await
        .unwrap();
    let kept = store
        .add_silence(&NewSilence {
            target: Some(shop()),
            starts_at: now - chrono::Duration::hours(1),
            ends_at: now + chrono::Duration::hours(1),
            reason: Some("current".into()),
            created_at: now - chrono::Duration::hours(1),
        })
        .await
        .unwrap();

    let removed = store.prune(Duration::from_secs(24 * 3600)).await.unwrap();

    assert_eq!(removed, 1, "only the silence that ended two days ago");
    assert_eq!(store.silences(now).await.unwrap(), vec![kept]);
}
