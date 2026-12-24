//! The operator is told once that BEACON cannot write its database, and once
//! when it can again; never per probe.
//!
//! Rationale: while writes fail, every probe logs its own failed writes and
//! `/api/ready` answers 503, but nothing says in one line what is wrong and
//! that it is BEACON's fault. `watch_writes` pings a real `SqliteStore`
//! whose writer is made read-only (`PRAGMA query_only`, as a read-only
//! filesystem fails writes) and then writable again; the news it tells is
//! collected through its `tell` callback.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::watch::{watch_writes, WriteNews};
use beacon_core::store::Store;
use tokio_util::sync::CancellationToken;

/// The watch's ping interval in these tests.
const TICK: Duration = Duration::from_millis(20);

type Told = Arc<Mutex<Vec<WriteNews>>>;

fn told(news: &Told) -> Vec<WriteNews> {
    news.lock().unwrap().clone()
}

/// Wait, bounded at 5 s, until `news` holds `n` items.
async fn wait_for(news: &Told, n: usize) {
    let started = Instant::now();
    while told(news).len() < n {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited 5 s for news number {n}; told so far: {:?}",
            told(news)
        );
        tokio::time::sleep(TICK).await;
    }
}

#[tokio::test]
async fn an_unwritable_database_is_told_once_and_its_return_once() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(&dir.path().join("beacon.db")).unwrap());
    let store: Arc<dyn Store> = sqlite.clone();
    let news: Told = Arc::default();
    let sink = Arc::clone(&news);
    let cancel = CancellationToken::new();
    let watch = tokio::spawn(watch_writes(store, TICK, cancel.clone(), move |n| {
        sink.lock().unwrap().push(n);
    }));

    tokio::time::sleep(TICK * 10).await;
    assert_eq!(told(&news), vec![], "a writable database is not news");

    sqlite.make_writer_read_only_for_test().await;
    wait_for(&news, 1).await;
    tokio::time::sleep(TICK * 20).await;

    sqlite.make_writer_writable_for_test().await;
    wait_for(&news, 2).await;
    tokio::time::sleep(TICK * 20).await;

    cancel.cancel();
    watch.await.unwrap();
    assert_eq!(
        told(&news),
        vec![
            WriteNews::CannotWrite {
                store: "write failed"
            },
            WriteNews::CanWriteAgain
        ],
        "each change must be told exactly once"
    );
}

/// Control: shutdown never waits for the watch.
#[tokio::test]
async fn the_watch_stops_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("beacon.db")).unwrap());
    let cancel = CancellationToken::new();
    let watch = tokio::spawn(watch_writes(
        store,
        Duration::from_secs(30),
        cancel.clone(),
        |_| {},
    ));
    tokio::time::sleep(TICK).await;

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), watch)
        .await
        .expect("the watch did not stop within 1 s of cancel")
        .unwrap();
}
