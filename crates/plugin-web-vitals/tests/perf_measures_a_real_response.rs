//! perf reports every phase as a sample, and a site that gives no response
//! is skipped, never Down: uptime owns the outage (user ruling).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::domain::Outcome;
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::metrics::perf::PerfMetric;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

#[tokio::test]
async fn perf_reports_each_phase_as_a_sample() {
    let s = TestServer::start(|_| ok(&[], "hello")).await;
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    let m = PerfMetric::new(Arc::new(Fetcher::default()))
        .probe(&t)
        .await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    for want in [
        "dns_ms",
        "connect_ms",
        "ttfb_ms",
        "transfer_ms",
        "total_ms",
        "bytes",
        "redirects",
    ] {
        assert!(names.contains(&want), "missing {want}: {names:?}");
    }
    assert!(!names.contains(&"tls_ms"), "no handshake on plain http");
    assert_eq!(m.samples.iter().find(|(n, _)| n == "bytes").unwrap().1, 5.0);
}

#[tokio::test]
async fn no_response_is_skipped_not_down() {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url("http://127.0.0.1:1/".parse().unwrap());
    let m = PerfMetric::new(Arc::new(Fetcher::default()))
        .probe(&t)
        .await;
    assert!(
        matches!(&m.outcome, Outcome::Skipped { reason } if reason.contains("no response")),
        "{:?}",
        m.outcome
    );
}
