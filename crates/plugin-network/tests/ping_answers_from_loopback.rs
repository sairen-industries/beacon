#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ping` against the machine's own loopback, over the same unprivileged
//! datagram ICMP socket BEACON uses in production. Loopback only: no test
//! here leaves the machine.
//!
//! These need datagram ICMP, which macOS always allows and Linux allows for
//! the groups in `net.ipv4.ping_group_range` (CI's Ubuntu allows every
//! group). Where it is refused the probe is Unmeasured naming that sysctl,
//! and the loopback tests fail with that text: they never silently pass.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::plugin::Metric;
use beacon_plugin_network::metrics::icmp::{IcmpError, Opener, SystemOpener};
use beacon_plugin_network::metrics::ping::PingMetric;

fn host_target(host: &str, count: u32) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = Address::Host {
        host: url::Host::parse(host).unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let block: toml::Value = toml::from_str(&format!("count = {count}")).unwrap();
    t.settings.insert(
        "network".to_string(),
        BTreeMap::from([("ping".to_string(), block)]),
    );
    t
}

fn sample(samples: &[(String, f64)], name: &str) -> Option<f64> {
    samples.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

const NEEDS: &str = "datagram ICMP must be allowed for this user's group \
                     (on Linux: sysctl net.ipv4.ping_group_range=\"0 2147483647\")";

#[tokio::test]
async fn pinging_ipv4_loopback_is_up() {
    let got = PingMetric::new().probe(&host_target("127.0.0.1", 3)).await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}; {NEEDS}");
    assert_eq!(sample(&got.samples, "loss_pct"), Some(0.0), "{got:?}");
    assert!(sample(&got.samples, "rtt_ms").is_some(), "{got:?}");
    assert!(sample(&got.samples, "rtt_max_ms").is_some(), "{got:?}");
    assert!(got.latency.is_some(), "latency is the mean: {got:?}");
}

#[tokio::test]
async fn pinging_ipv6_loopback_uses_icmpv6() {
    if std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("skipped: no IPv6 loopback");
        return;
    }

    // An ICMPv4 socket cannot send to ::1, so an answer proves the probe
    // picked the socket family from the address.
    let got = PingMetric::new().probe(&host_target("[::1]", 3)).await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}; {NEEDS}");
    assert_eq!(sample(&got.samples, "loss_pct"), Some(0.0), "{got:?}");
}

/// The OS refusing the socket, as a hardened host or a Kubernetes pod
/// whose `ping_group_range` excludes BEACON's group does.
struct Refused;

impl Opener for Refused {
    fn open(&self, _addr: &IpAddr) -> Result<socket2::Socket, IcmpError> {
        // EACCES: 13 on Linux and macOS alike.
        Err(std::io::Error::from_raw_os_error(13).into())
    }
}

#[tokio::test]
async fn a_refused_socket_is_unmeasured_never_down() {
    let metric = PingMetric::with_opener(Arc::new(Refused));

    let got = metric.probe(&host_target("127.0.0.1", 3)).await;

    // BEACON's own limit is never the host's outage.
    match &got.outcome {
        Outcome::Unmeasured { reason } => {
            assert!(reason.contains("net.ipv4.ping_group_range"), "{reason}")
        }
        other => panic!("expected Unmeasured, got {other:?}"),
    }
    assert!(got.samples.is_empty(), "nothing was measured: {got:?}");
}

#[tokio::test]
async fn an_unresolvable_name_is_dns() {
    let got = PingMetric::new()
        .probe(&host_target("nothing.invalid", 3))
        .await;

    assert_eq!(
        got.outcome,
        Outcome::Down {
            reason: DownReason::Dns
        },
        "{got:?}"
    );
}

/// Refuses the first socket asked for (EINVAL, so `IcmpError::Other`, not
/// a permission problem), then opens real ones.
#[derive(Default)]
struct FirstRefused {
    refused: AtomicBool,
}

impl Opener for FirstRefused {
    fn open(&self, addr: &IpAddr) -> Result<socket2::Socket, IcmpError> {
        if self.refused.swap(true, Ordering::SeqCst) {
            SystemOpener.open(addr)
        } else {
            Err(std::io::Error::from_raw_os_error(22).into())
        }
    }
}

/// A name whose first address BEACON cannot ping, and whose second
/// answers, is Up: the second address is tried within the same timeout.
#[tokio::test]
async fn a_name_answers_on_its_second_address() {
    let mut ips: Vec<IpAddr> = Vec::new();
    for addr in tokio::net::lookup_host(("localhost", 0)).await.unwrap() {
        if !ips.contains(&addr.ip()) {
            ips.push(addr.ip());
        }
    }
    if ips.len() < 2 {
        eprintln!("skipped: localhost has fewer than two addresses: {ips:?}");
        return;
    }
    if ips.iter().any(IpAddr::is_ipv6) && std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("skipped: no IPv6 loopback");
        return;
    }

    let got = PingMetric::with_opener(Arc::new(FirstRefused::default()))
        .probe(&host_target("localhost", 3))
        .await;

    assert_eq!(got.outcome, Outcome::Up { status: 0 }, "{got:?}; {NEEDS}");
    assert_eq!(sample(&got.samples, "loss_pct"), Some(0.0), "{got:?}");
}
