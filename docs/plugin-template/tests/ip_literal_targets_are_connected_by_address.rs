//! A target given as an IP literal is connected to by address, never looked
//! up in DNS.
//!
//! Rationale: `url.host_str()` for `https://[::1]/` is `"[::1]"`, brackets
//! included. Passed to DNS it fails to resolve, so the probe reported a
//! customer DNS outage for a reachable IPv6 target: BEACON's own parsing
//! mistake shown as the site's fault. `tls.rs` fixed this in its own `peer`;
//! the template must not hand the bug to every plugin copied from it. No
//! network is needed: nothing listens on port 1, so the probe must fail at
//! connect.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_template::metrics::example::ExampleMetric;

fn target_on_port_1(url: &str) -> Target {
    let example = toml::Value::try_from(BTreeMap::from([("port".to_string(), 1_i64)])).unwrap();
    let settings = BTreeMap::from([(
        "template".to_string(),
        BTreeMap::from([("example".to_string(), example)]),
    )]);
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(30),
        timeout: Duration::from_secs(2),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(300),
        remind_every: None,
        settings,
        scope: Default::default(),
    }
}

#[tokio::test]
async fn an_ipv6_literal_target_fails_at_connect_not_at_dns() {
    let measurement = ExampleMetric::default()
        .probe(&target_on_port_1("https://[::1]/"))
        .await;
    match measurement.outcome {
        Outcome::Down {
            reason: DownReason::ConnectRefused | DownReason::ConnectTimeout,
        } => {}
        other => panic!("an IPv6 literal must be connected to by address; got {other:?}"),
    }
}

#[tokio::test]
async fn an_ipv4_literal_target_fails_at_connect_not_at_dns() {
    let measurement = ExampleMetric::default()
        .probe(&target_on_port_1("https://127.0.0.1/"))
        .await;
    match measurement.outcome {
        Outcome::Down {
            reason: DownReason::ConnectRefused | DownReason::ConnectTimeout,
        } => {}
        other => panic!("an IPv4 literal must be connected to by address; got {other:?}"),
    }
}

/// A host target's own port is the one checked: the `port` setting is
/// only the fallback for a URL target or a host with no port. Nothing
/// listens on the setting's port 1, so probing it would be Down.
#[tokio::test]
async fn a_host_target_is_probed_on_its_own_port() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut target = target_on_port_1("https://127.0.0.1/");
    target.address = beacon_core::domain::Address::Host {
        host: beacon_core::config::parse_host("127.0.0.1").unwrap(),
        port: Some(port),
    };

    let measurement = ExampleMetric::default().probe(&target).await;

    assert!(
        matches!(measurement.outcome, Outcome::Up { .. }),
        "the host target's port {port} listens; got {:?}",
        measurement.outcome
    );
}
