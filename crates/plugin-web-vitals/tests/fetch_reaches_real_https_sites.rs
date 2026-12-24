//! The measured fetch against real https sites, not the loopback server.
//!
//! Rationale (spec §8): the loopback `TestServer` speaks plain http only, so
//! the fetch's TLS arm (the platform verifier, the timed handshake, `Host`
//! over TLS) and a real certificate failure mapping to `NoResponse` are
//! proven only here.
//!
//! These tests need outbound network. They are `#[ignore]` by default so CI
//! without egress stays green; run with `--ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_plugin_web_vitals::metrics::fetch::{fetch, FetchFailure};

#[tokio::test]
#[ignore = "needs outbound network"]
async fn a_real_https_fetch_times_every_phase_including_the_handshake() {
    let url: url::Url = "https://example.com/".parse().unwrap();
    let report = fetch(&url, Duration::from_secs(10), 0).await.unwrap();

    assert_eq!(report.status, 200);
    let tls = report.tls.expect("an https fetch times its handshake");
    assert!(tls > Duration::ZERO, "the handshake took time: {tls:?}");
    assert_eq!(
        report.total,
        report.dns + report.connect + tls + report.ttfb + report.transfer,
        "total is the sum of the phases"
    );
    assert!(report.bytes > 0, "the body was read");
    assert_eq!(report.url.scheme(), "https");
}

/// Review Focus 1, end to end: `uptime` and `tls` page for a bad
/// certificate, so the fetch must call it the site's `NoResponse` (which
/// `perf` and `headers` skip), never BEACON's own fault.
#[tokio::test]
#[ignore = "needs outbound network"]
async fn an_expired_certificate_is_no_response_not_a_beacon_fault() {
    let url: url::Url = "https://expired.badssl.com/".parse().unwrap();
    match fetch(&url, Duration::from_secs(10), 0).await {
        Err(FetchFailure::NoResponse(reason)) => {
            assert!(
                reason.starts_with("tls handshake failed"),
                "the reason names the layer: {reason}"
            );
            assert!(
                !reason.contains("https://"),
                "the reason never embeds the URL: {reason}"
            );
        }
        other => panic!("expected NoResponse for an expired certificate, got {other:?}"),
    }
}
