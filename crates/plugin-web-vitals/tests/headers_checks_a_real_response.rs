//! headers judges the response a visitor gets, and fetches for itself only
//! when perf has nothing recent to share.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::domain::Outcome;
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::metrics::headers::HeadersMetric;
use beacon_plugin_web_vitals::metrics::perf::PerfMetric;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

#[tokio::test]
async fn plain_http_without_explicit_required_is_advisory_up() {
    let s = TestServer::start(|_| ok(&["X-Content-Type-Options: nosniff"], "x")).await;
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    let m = HeadersMetric::new(Arc::new(Fetcher::default()))
        .probe(&t)
        .await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    let sample = |n: &str| m.samples.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(sample("score"), Some(100.0));
    assert_eq!(sample("nosniff"), Some(1.0));
    assert_eq!(sample("csp"), Some(0.0));
    assert_eq!(sample("hsts"), None, "not applicable on plain http");
}

#[tokio::test]
async fn a_missing_required_header_is_degraded_and_named_in_the_samples() {
    let s = TestServer::start(|_| ok(&["X-Content-Type-Options: nosniff"], "x")).await;
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    t.settings.insert(
        "web-vitals".to_string(),
        std::collections::BTreeMap::from([(
            "headers".to_string(),
            toml::Value::try_from(std::collections::BTreeMap::from([(
                "required".to_string(),
                "nosniff,csp".to_string(),
            )]))
            .unwrap(),
        )]),
    );
    let m = HeadersMetric::new(Arc::new(Fetcher::default()))
        .probe(&t)
        .await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let sample = |n: &str| m.samples.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(sample("nosniff"), Some(1.0));
    assert_eq!(sample("csp"), Some(0.0));
    assert_eq!(sample("hsts"), None, "not applicable on plain http");
}

#[tokio::test]
async fn headers_reuses_perfs_fetch_and_fetches_alone_when_perf_has_not() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    let fetcher = Arc::new(Fetcher::default());
    let headers = HeadersMetric::new(fetcher.clone());

    headers.probe(&t).await;
    assert_eq!(
        s.requests(),
        1,
        "nothing to reuse: headers fetched for itself"
    );
    PerfMetric::new(fetcher.clone()).probe(&t).await;
    headers.probe(&t).await;
    assert_eq!(
        s.requests(),
        2,
        "after perf's fetch, headers made no request of its own"
    );
}

/// Review Focus 4: with `perf`'s interval overridden to hours, `headers`
/// must not re-judge a fetch older than its own interval. It reuses
/// `perf`'s fetch only within the shorter of the two intervals, plus 10%.
#[tokio::test]
async fn headers_does_not_reuse_a_fetch_older_than_its_own_interval() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    let interval = |i: &str| {
        toml::Value::try_from(std::collections::BTreeMap::from([(
            "interval".to_string(),
            i.to_string(),
        )]))
        .unwrap()
    };
    t.settings.insert(
        "web-vitals".to_string(),
        std::collections::BTreeMap::from([
            ("perf".to_string(), interval("6h")),
            ("headers".to_string(), interval("200ms")),
        ]),
    );
    let fetcher = Arc::new(Fetcher::default());
    let headers = HeadersMetric::new(fetcher.clone());

    PerfMetric::new(fetcher.clone()).probe(&t).await;
    headers.probe(&t).await;
    assert_eq!(
        s.requests(),
        1,
        "within headers' interval: perf's fetch reused"
    );
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    headers.probe(&t).await;
    assert_eq!(
        s.requests(),
        2,
        "older than headers' own interval: fetched afresh, not re-judged"
    );
}

#[tokio::test]
async fn no_response_is_skipped() {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url("http://127.0.0.1:1/".parse().unwrap());
    let m = HeadersMetric::new(Arc::new(Fetcher::default()))
        .probe(&t)
        .await;
    assert!(
        matches!(m.outcome, Outcome::Skipped { .. }),
        "{:?}",
        m.outcome
    );
}
