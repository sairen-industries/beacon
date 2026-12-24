#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `port` against real sockets: an open port is Up with its connect time,
//! and each way a connect fails is named for the layer that failed.
//!
//! Loopback, plus two addresses no packet reaches a host at: `224.0.0.1`, a
//! multicast address both Linux and macOS refuse a TCP connect to before
//! sending anything (a real "could not connect" with no network), and the
//! non-routable `10.255.255.1`, whose connect never completes.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::plugin::Metric;
use beacon_plugin_network::metrics::port::PortMetric;

fn host_target(host: &str, port: u16, timeout: Duration) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = Address::Host {
        host: url::Host::parse(host).unwrap(),
        port: Some(port),
    };
    t.timeout = timeout;
    t
}

fn connect_ms(samples: &[(String, f64)]) -> Option<f64> {
    samples
        .iter()
        .find(|(name, _)| name == "connect_ms")
        .map(|(_, v)| *v)
}

#[tokio::test]
async fn an_open_port_is_up() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = host_target("127.0.0.1", port, Duration::from_secs(5));

    let got = PortMetric.probe(&target).await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}");
    let ms = connect_ms(&got.samples).expect("connect_ms is sampled");
    assert!(ms >= 0.0, "{ms}");
    assert!(
        got.latency.is_some(),
        "latency is the connect time: {got:?}"
    );
}

#[tokio::test]
async fn a_closed_port_is_refused() {
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let target = host_target("127.0.0.1", port, Duration::from_secs(5));

    let got = PortMetric.probe(&target).await;

    assert_eq!(
        got.outcome,
        Outcome::Down {
            reason: DownReason::ConnectRefused
        },
        "{got:?}"
    );
}

#[tokio::test]
async fn a_connect_that_never_completes_times_out() {
    // A non-routable address: the SYN goes nowhere, so only the target's
    // timeout ends the probe.
    let target = host_target("10.255.255.1", 9, Duration::from_millis(300));

    let started = Instant::now();
    let got = PortMetric.probe(&target).await;
    let took = started.elapsed();

    assert_eq!(
        got.outcome,
        Outcome::Down {
            reason: DownReason::ConnectTimeout
        },
        "{got:?}"
    );
    assert!(took < Duration::from_secs(1), "took {took:?}");
}

/// A connect the operating system refuses at once, neither refused by the
/// host nor timed out, names itself in the system's words. Those words and
/// their errno differ between Linux and macOS, so only the prefix is
/// asserted.
#[tokio::test]
async fn an_address_that_cannot_be_reached_names_itself() {
    let target = host_target("224.0.0.1", 9, Duration::from_secs(5));

    let started = Instant::now();
    let got = PortMetric.probe(&target).await;
    let took = started.elapsed();

    assert!(
        took < Duration::from_secs(2),
        "a TCP connect to a multicast address was not refused at once here: \
         this test's premise does not hold (took {took:?})"
    );
    let prefix = "could not connect: ";
    match &got.outcome {
        Outcome::Down {
            reason: DownReason::Check(m),
        } => assert!(
            m.starts_with(prefix) && m.len() > prefix.len(),
            "names the failure: {m}"
        ),
        other => panic!("neither a refusal nor a timeout: {other:?}"),
    }
}

#[tokio::test]
async fn an_unresolvable_name_is_dns() {
    let target = host_target("nothing.invalid", 443, Duration::from_secs(5));

    let got = PortMetric.probe(&target).await;

    assert_eq!(
        got.outcome,
        Outcome::Down {
            reason: DownReason::Dns
        },
        "{got:?}"
    );
}

#[tokio::test]
async fn a_slow_connect_is_degraded() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut target = host_target("127.0.0.1", port, Duration::from_secs(5));
    target.settings.insert(
        "network".to_string(),
        BTreeMap::from([(
            "port".to_string(),
            toml::from_str::<toml::Value>("degraded_above = \"0ms\"").unwrap(),
        )]),
    );

    let got = PortMetric.probe(&target).await;

    assert!(
        matches!(&got.outcome, Outcome::Degraded { status: 0, reason: Some(r) }
            if r.starts_with("connected in ") && r.ends_with(" ms, over the 0s limit")),
        "{got:?}"
    );
    assert!(connect_ms(&got.samples).is_some(), "{got:?}");
}

#[tokio::test]
async fn an_unbounded_timeout_still_probes() {
    // Config and API parse `timeout` with humantime and set no upper bound,
    // so `timeout = "18446744073709551615s"` is accepted. The probe must
    // still answer, never panic and kill the target's task while the
    // supervisor reports it monitored.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = host_target("127.0.0.1", port, Duration::from_secs(u64::MAX));

    let got = PortMetric.probe(&target).await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}");
}
