//! A TLS target given as an IP literal is connected to by address, never
//! looked up in DNS.
//!
//! Rationale: `url.host_str()` for `https://[::1]/` is `"[::1]"`, brackets
//! included. Passed to DNS it fails to resolve, and the probe reported a
//! customer DNS outage for a perfectly reachable IPv6 target. No network is
//! needed: nothing listens on port 1, so the probe must fail at connect.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::tls::TlsMetric;

fn target(url: &str) -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(60),
        timeout: Duration::from_secs(2),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(300),
        remind_every: None,
        settings: Default::default(),
        scope: Default::default(),
    }
}

#[tokio::test]
async fn an_ipv6_literal_target_fails_at_connect_not_at_dns() {
    let measurement = TlsMetric::default()
        .probe(&target("https://[::1]:1/"))
        .await;
    // Any connect failure proves "not DNS". On a machine with no IPv6
    // loopback the connect to `[::1]` fails at once, and is named.
    match measurement.outcome {
        Outcome::Down {
            reason: DownReason::ConnectRefused | DownReason::ConnectTimeout,
        } => {}
        Outcome::Down {
            reason: DownReason::Check(m),
        } if m.starts_with("could not connect: ") => {}
        other => panic!("an IPv6 literal must be connected to by address; got {other:?}"),
    }
}

#[test]
fn prepare_accepts_names_and_ip_literals_and_rejects_invalid_names() {
    let metric = TlsMetric::default();
    for ok in [
        "https://example.com/",
        "https://127.0.0.1/",
        "https://[::1]:8443/",
    ] {
        assert!(metric.prepare(&target(ok)).is_ok(), "{ok} must prepare");
    }
    for bad in ["https://-bad-.example/", "https://a..b/"] {
        let err = metric.prepare(&target(bad)).expect_err(bad);
        assert!(
            err.to_string().contains("not a valid TLS server name"),
            "{bad}: {err}"
        );
    }
}

#[test]
fn tls_applies_only_to_https_targets() {
    let metric = TlsMetric::default();
    assert!(metric.applies_to(&target("https://example.com/")));
    assert!(!metric.applies_to(&target("http://example.com/")));
}
