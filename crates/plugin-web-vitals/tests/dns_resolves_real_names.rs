//! DNS resolution against the real internet, not a fake resolver.
//!
//! Rationale: only a real resolver shows that the system configuration
//! loads, that TTLs come back from the answer, and that NXDOMAIN reads as
//! `Down(Dns)`. These tests need outbound network. They are `#[ignore]` by
//! default so CI without egress stays green; run with `--ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::dns::DnsMetric;

fn target(url: &str) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(url.parse().unwrap());
    t
}

fn sample(samples: &[(String, f64)], name: &str) -> Option<f64> {
    samples.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

#[tokio::test]
#[ignore = "needs outbound network"]
async fn example_com_resolves_with_a_ttl_and_a_resolve_time() {
    let metric = DnsMetric::default();
    let t = target("https://example.com/");
    metric.prepare(&t).unwrap();

    let got = metric.probe(&t).await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}");
    assert!(
        sample(&got.samples, "address_count").unwrap() >= 1.0,
        "{got:?}"
    );
    assert!(sample(&got.samples, "ttl_s").unwrap() > 0.0, "{got:?}");
    assert!(sample(&got.samples, "resolve_ms").is_some(), "{got:?}");
}

#[tokio::test]
#[ignore = "needs outbound network"]
async fn a_name_that_does_not_exist_is_down_dns() {
    let metric = DnsMetric::default();
    let t = target("https://no-such-host.invalid/");
    metric.prepare(&t).unwrap();

    let got = metric.probe(&t).await;

    assert_eq!(
        got.outcome,
        Outcome::Down {
            reason: DownReason::Dns
        },
        "{got:?}"
    );
}
