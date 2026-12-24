//! content judges the body of the page a visitor gets, on the shared
//! fetch, and leaves every failure it cannot judge to uptime or to
//! Unmeasured.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::content::ContentMetric;
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::metrics::perf::PerfMetric;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

/// `sample_target` at `url` with `[target.settings.web-vitals.content]`
/// parsed from `content` (TOML).
fn target(url: url::Url, content: &str) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(url);
    t.settings.insert(
        "web-vitals".to_string(),
        BTreeMap::from([("content".to_string(), toml::from_str(content).unwrap())]),
    );
    t
}

fn content() -> ContentMetric {
    ContentMetric::new(Arc::new(Fetcher::default()))
}

fn sample(samples: &[(String, f64)], name: &str) -> Option<f64> {
    samples.iter().find(|(k, _)| k == name).map(|(_, v)| *v)
}

#[tokio::test]
async fn an_expected_phrase_found_is_up_and_missing_is_down() {
    const PAGE: &str = "<h1>Welcome</h1><button>Add to basket</button>";
    let s = TestServer::start(|_| ok(&[], PAGE)).await;

    let m = content()
        .probe(&target(s.url("/"), "expect = \"add to basket\""))
        .await;
    assert_eq!(m.outcome, Outcome::Up { status: 200 });
    assert_eq!(sample(&m.samples, "matched"), Some(1.0));
    assert_eq!(sample(&m.samples, "bytes"), Some(PAGE.len() as f64));
    assert_eq!(m.latency, None);

    let m = content()
        .probe(&target(s.url("/"), "expect = \"Welcome, Checkout\""))
        .await;
    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::Check("page does not contain \"Checkout\"".to_string())
        }
    );
    assert_eq!(sample(&m.samples, "matched"), Some(0.0));
    assert_eq!(sample(&m.samples, "bytes"), Some(PAGE.len() as f64));
}

#[tokio::test]
async fn a_non_2xx_page_is_skipped_not_down() {
    let s = TestServer::start(|_| {
        let body = "<h1>Service Unavailable</h1>";
        format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    })
    .await;
    let m = content()
        .probe(&target(s.url("/"), "expect = \"Add to basket\""))
        .await;
    assert_eq!(
        m.outcome,
        Outcome::Skipped {
            reason: "status 503: uptime reports it".to_string()
        }
    );
}

#[tokio::test]
async fn no_response_is_skipped() {
    let m = content()
        .probe(&target(
            "http://127.0.0.1:1/".parse().unwrap(),
            "expect = \"Add to basket\"",
        ))
        .await;
    assert_eq!(
        m.outcome,
        Outcome::Skipped {
            reason: "no response: uptime reports it".to_string()
        }
    );
}

/// Review Focus 1: BEACON never asks for a compressed body, but a server
/// may send one anyway. Every phrase would then look missing, so the
/// verdict is Unmeasured naming the encoding, never Down.
#[tokio::test]
async fn a_compressed_body_is_unmeasured_never_down() {
    let s = TestServer::start(|_| {
        let body: &[u8] = &[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xff];
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    })
    .await;
    let m = content()
        .probe(&target(s.url("/"), "expect = \"Add to basket\""))
        .await;
    match &m.outcome {
        Outcome::Unmeasured { reason } => assert!(reason.contains("gzip"), "{reason}"),
        other => panic!("expected Unmeasured naming gzip, got {other:?}"),
    }
}

/// Positive control: content judges perf's recent fetch and asks the site
/// for nothing of its own.
#[tokio::test]
async fn content_reads_perfs_recent_fetch() {
    let s = TestServer::start(|_| ok(&[], "Add to basket")).await;
    let t = target(s.url("/"), "expect = \"Add to basket\"");
    let f = Arc::new(Fetcher::default());
    PerfMetric::new(f.clone()).probe(&t).await;
    ContentMetric::new(f).probe(&t).await;
    assert_eq!(s.requests(), 1, "content reused perf's fetch");
}
