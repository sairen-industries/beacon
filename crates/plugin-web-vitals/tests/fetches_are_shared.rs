//! perf and headers share one fetch per cycle instead of each requesting
//! the customer's site.
//!
//! Rationale (row 2.5): five metrics must not mean five requests per cycle.
//! Proven by counting requests at the server, not by inspecting the cache.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::Target;
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

fn target(url: url::Url) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(url);
    t
}

#[tokio::test]
async fn a_recent_fetch_is_reused_within_max_age() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Fetcher::default();
    let t = target(s.url("/"));
    fetcher.fetch_fresh(&t, 0).await.unwrap();
    fetcher
        .fetch_recent(&t, 0, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 1, "headers reuses perf's fetch");
}

#[tokio::test]
async fn with_no_recent_fetch_the_consumer_fetches_for_itself() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Fetcher::default();
    let t = target(s.url("/"));
    fetcher
        .fetch_recent(&t, 0, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 1, "nothing to reuse yet: one fetch, not none");
    tokio::time::sleep(Duration::from_millis(50)).await;
    fetcher
        .fetch_recent(&t, 0, Duration::from_millis(10))
        .await
        .unwrap();
    assert_eq!(s.requests(), 2, "older than max_age: fetched again");
}

#[tokio::test]
async fn concurrent_fresh_fetches_share_one_request() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Arc::new(Fetcher::default());
    let t = target(s.url("/"));
    let (a, b) = tokio::join!(fetcher.fetch_fresh(&t, 0), fetcher.fetch_fresh(&t, 0));
    a.unwrap();
    b.unwrap();
    assert_eq!(s.requests(), 1, "two callers in flight share one fetch");
}

#[tokio::test]
async fn targets_do_not_share() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Fetcher::default();
    let a = target(s.url("/a"));
    let mut b = target(s.url("/b"));
    b.id = beacon_core::domain::TargetId("other".into());
    fetcher.fetch_fresh(&a, 0).await.unwrap();
    fetcher
        .fetch_recent(&b, 0, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 2);
}

/// The Fetcher outlives a target's restart, as `UptimeMetric`'s client
/// cache does (slice 1's I7), so an edited target keeps its `TargetId`. A
/// fetch of the old URL or redirect limit must not answer for the new one.
#[tokio::test]
async fn an_edited_target_is_not_served_its_old_fetch() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Fetcher::default();
    let old = target(s.url("/old"));
    let edited = target(s.url("/new"));
    fetcher.fetch_fresh(&old, 0).await.unwrap();
    fetcher
        .fetch_recent(&edited, 0, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 2, "a new URL under the same id is fetched");
    fetcher
        .fetch_recent(&edited, 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 3, "a new redirect limit is fetched");
}

/// Each target keeps its own slot: another target's fetch neither evicts
/// this target's stored fetch (so `headers` would refetch) nor queues it
/// behind the same lock. Unlike `targets_do_not_share`, the second target
/// fetching in between is what would break a shared slot.
#[tokio::test]
async fn another_targets_fetch_does_not_evict_this_ones() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Fetcher::default();
    let a = target(s.url("/a"));
    let mut b = target(s.url("/b"));
    b.id = beacon_core::domain::TargetId("other".into());
    fetcher.fetch_fresh(&a, 0).await.unwrap();
    fetcher.fetch_fresh(&b, 0).await.unwrap();
    fetcher
        .fetch_recent(&a, 0, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(s.requests(), 2, "a's fetch is still reused after b's");
}
