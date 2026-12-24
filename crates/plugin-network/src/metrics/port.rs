//! The `port` metric: does a host target's TCP port accept a connection.
//!
//! Rationale: connect-only. A completed TCP handshake is what every
//! service behind a port has in common, so the check needs no protocol and
//! sends nothing: the stream is dropped as soon as it connects, and the
//! service never sees a request it could log as garbage. What the service
//! answers is a job for a protocol-aware metric, not this one.
//!
//! Every resolved address is tried in turn under one deadline, because a
//! name often resolves to an IPv6 address first on a network with no IPv6
//! route. Stopping at that first failure would report a reachable service
//! as Down: the network's quirk shown as the customer's outage. When every
//! address fails, a refusal outranks a timeout and a timeout outranks a
//! failure that came at once, so an address BEACON's own network cannot
//! reach never hides what another answered; among equals the first
//! address's failure names the reason. The target's `timeout` bounds the
//! whole probe, resolution included.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;
use tokio::time::Instant;

use super::resolve::resolve;

/// `[target.settings.network.port]`.
///
/// `deny_unknown_fields`: a typo'd `degraded_abve` must fail `prepare`
/// loudly, not leave the threshold silently unset.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PortConfig {
    /// How often to probe.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Connect time above which an open port is Degraded. Unset by default:
    /// connect time is measured but never judged slow.
    #[serde(with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(30),
            degraded_above: None,
        }
    }
}

/// This target's `port` settings, or the defaults when it sets none.
///
/// A malformed block is an error, never a fallback to defaults: the
/// defaults judge nothing slow, so falling back would silently drop the
/// threshold the operator asked for.
fn port_settings(target: &Target) -> Result<PortConfig, String> {
    match target.metric_settings("network", "port") {
        Some(value) => value
            .clone()
            .try_into()
            .map_err(|e| format!("invalid [target.settings.network.port]: {e}")),
        None => Ok(PortConfig::default()),
    }
}

/// The host and port this metric connects to: a host target with a port.
/// Every address kind is named, with no `_ =>` arm, so a new kind must
/// decide here.
fn host_and_port(target: &Target) -> Option<(&url::Host, u16)> {
    match &target.address {
        Address::Host {
            host,
            port: Some(port),
        } => Some((host, *port)),
        Address::Host { port: None, .. } => None,
        Address::Url(_) => None,
        Address::Heartbeat { .. } => None,
    }
}

fn unmeasured(reason: String) -> Measurement {
    Measurement {
        outcome: Outcome::Unmeasured { reason },
        latency: None,
        samples: Vec::new(),
    }
}

/// TCP connect to a host target's port.
///
/// Holds nothing per target: settings are read fresh on every probe, so
/// the default `forget` has nothing to drop.
#[derive(Debug, Default)]
pub struct PortMetric;

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new("connect_ms", Unit::Ms, "Connect time")];

#[async_trait]
impl Metric for PortMetric {
    fn id(&self) -> &str {
        "port"
    }

    /// Whether the port opens at all: a Down here is the service being gone.
    fn is_availability(&self) -> bool {
        true
    }

    fn interval(&self) -> Duration {
        PortConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A host target with a port. A host without one has nothing to
    /// connect to, and a URL target is web-vitals' to check.
    fn applies_to(&self, target: &Target) -> bool {
        host_and_port(target).is_some()
    }

    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        port_settings(target).map(|_| ()).map_err(PrepareError)
    }

    /// Resolve, then connect to each address in order until one accepts,
    /// all under one deadline of the target's `timeout`. A name that
    /// resolves to nothing, or not before the deadline, is Down(Dns).
    async fn probe(&self, target: &Target) -> Measurement {
        let config = match port_settings(target) {
            Ok(config) => config,
            Err(e) => {
                return unmeasured(format!("{e}; prepare() should have rejected this target"))
            }
        };
        let Some((host, port)) = host_and_port(target) else {
            return unmeasured(
                "port needs a host target with a port; applies_to should have excluded this target"
                    .to_string(),
            );
        };
        let deadline = deadline_after(target.timeout);

        let addrs = match tokio::time::timeout_at(deadline, resolve(host, port)).await {
            Ok(Ok(addrs)) => addrs,
            Ok(Err(())) | Err(_) => return down(DownReason::Dns),
        };

        match connect_any(&addrs, deadline).await {
            Ok(latency) => {
                let outcome = match config.degraded_above {
                    Some(limit) if latency > limit => Outcome::Degraded {
                        status: 0,
                        reason: Some(format!(
                            "connected in {} ms, over the {} limit",
                            latency.as_millis(),
                            humantime_serde::re::humantime::format_duration(limit)
                        )),
                    },
                    _ => Outcome::Up { status: 0 },
                };
                Measurement {
                    outcome,
                    latency: Some(latency),
                    samples: vec![("connect_ms".into(), latency.as_secs_f64() * 1000.0)],
                }
            }
            Err(reason) => down(reason),
        }
    }

    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        // `url::Host`'s Display brackets an IPv6 address, so the port that
        // follows cannot be read as part of it.
        let (host, port) = host_and_port(target)?;
        match facts.change {
            AlertChange::Down => facts
                .reason
                .map(|reason| format!("Port {port} on {host}: {reason}")),
            AlertChange::Recovered => Some(format!("Port {port} on {host} is open again")),
            AlertChange::Degraded => facts
                .samples
                .iter()
                .find(|(name, _)| name == "connect_ms")
                .map(|(_, ms)| format!("Port {port} on {host} is slow to connect ({ms:.0} ms)")),
            AlertChange::Improved => Some(format!("Port {port} on {host} connects quickly again")),
        }
    }
}

/// Roughly 30 years: tokio's own stand-in for "never", which it uses when
/// a timeout overflows. 1000 years overflows `Instant` on macOS.
pub(crate) const FAR_FUTURE: Duration = Duration::from_secs(86400 * 365 * 30);

/// The instant `timeout` from now, or a far-future one when that overflows.
///
/// Config and API parse `timeout` with no upper bound, so a huge one is a
/// valid setting. A plain `Instant + Duration` panics on overflow, which
/// would kill the target's probe task while the supervisor still reports
/// the target as monitored. Saturating matches `tokio::time::timeout`.
pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or_else(|| now + FAR_FUTURE)
}

fn down(reason: DownReason) -> Measurement {
    Measurement {
        outcome: Outcome::Down { reason },
        latency: None,
        samples: Vec::new(),
    }
}

/// Connect to each of `addrs` in order until one accepts, before
/// `deadline`, and drop the stream at once. Returns the connect time of
/// the address that accepted.
///
/// One attempt that fails is ConnectRefused when refused, and
/// ConnectTimeout when the operating system gave up waiting. Any other
/// error is `could not connect: ` and the operating system's words for it,
/// such as `No route to host (os error 113)`. Each attempt may use all the
/// time left; the deadline passing counts as a timeout and ends the probe
/// without trying the rest.
///
/// When every address fails, a refusal outranks a timeout and a timeout
/// outranks a failure that came at once, because an address that fails at
/// once (no IPv6 route) may say only that BEACON's own network cannot
/// reach it. Among failures of the same kind the first address's wins. No
/// address at all is Dns: nothing resolved to try. The same rule as
/// web-vitals' `net::connect_tcp_any`.
pub(crate) async fn connect_any(
    addrs: &[SocketAddr],
    deadline: Instant,
) -> Result<Duration, DownReason> {
    connect_any_with(addrs, deadline, tokio::net::TcpStream::connect).await
}

/// `connect_any` over a given connect function, so a test can script an
/// unreachable address. Production passes `tokio::net::TcpStream::connect`.
async fn connect_any_with<F, Fut>(
    addrs: &[SocketAddr],
    deadline: Instant,
    mut connect: F,
) -> Result<Duration, DownReason>
where
    F: FnMut(SocketAddr) -> Fut,
    Fut: Future<Output = std::io::Result<tokio::net::TcpStream>>,
{
    let mut kept: Option<DownReason> = None;
    for &addr in addrs {
        let started = Instant::now();
        match tokio::time::timeout_at(deadline, connect(addr)).await {
            Ok(Ok(stream)) => {
                let connected = started.elapsed();
                drop(stream);
                return Ok(connected);
            }
            Ok(Err(e)) => keep_stronger(&mut kept, attempt_failure(&e)),
            Err(_) => {
                keep_stronger(&mut kept, DownReason::ConnectTimeout);
                return Err(kept.unwrap_or(DownReason::ConnectTimeout));
            }
        }
    }
    Err(kept.unwrap_or(DownReason::Dns))
}

/// A connect failure that is neither a refusal nor a timeout, in the
/// operating system's words: `could not connect: No route to host (os
/// error 113)`. A copy of web-vitals' `net::could_not_connect` (the plugins
/// do not depend on each other), with the same text.
fn could_not_connect(detail: &dyn std::fmt::Display) -> DownReason {
    DownReason::Check(format!("could not connect: {detail}"))
}

/// One failed attempt: `ConnectionRefused` is ConnectRefused, `TimedOut`
/// is ConnectTimeout, anything else `could_not_connect(e)`. An `io::Error`
/// from a connect to a resolved address names no address or host.
fn attempt_failure(e: &std::io::Error) -> DownReason {
    match e.kind() {
        std::io::ErrorKind::ConnectionRefused => DownReason::ConnectRefused,
        std::io::ErrorKind::TimedOut => DownReason::ConnectTimeout,
        _ => could_not_connect(e),
    }
}

/// How much a failure says about the target: a refusal is its answer, a
/// timeout means nothing came back, and a failure at once may be only
/// BEACON's own network.
fn rank(reason: &DownReason) -> u8 {
    match reason {
        DownReason::ConnectRefused => 2,
        DownReason::ConnectTimeout => 1,
        _ => 0,
    }
}

/// Keep whichever of `kept` and `new` says more about the target:
/// ConnectRefused over ConnectTimeout over anything else; on a tie the
/// one already kept (the earlier address). A copy of web-vitals'.
fn keep_stronger(kept: &mut Option<DownReason>, new: DownReason) {
    match kept {
        Some(old) if rank(old) >= rank(&new) => {}
        _ => *kept = Some(new),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use beacon_core::domain::Address;
    use beacon_core::notify::{AlertChange, AlertFacts};
    use beacon_core::plugin::Metric;

    use super::*;

    fn host_target(host: &str, port: Option<u16>) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.address = Address::Host {
            host: url::Host::parse(host).unwrap(),
            port,
        };
        t
    }

    fn with_port_block(mut t: Target, block: &str) -> Target {
        let value: toml::Value = toml::from_str(block).unwrap();
        t.settings.insert(
            "network".to_string(),
            BTreeMap::from([("port".to_string(), value)]),
        );
        t
    }

    fn facts<'a>(
        change: AlertChange,
        reason: Option<&'a DownReason>,
        samples: &'a [(String, f64)],
    ) -> AlertFacts<'a> {
        AlertFacts {
            change,
            reason,
            samples,
            outage: None,
        }
    }

    #[tokio::test]
    async fn port_tries_the_next_address_after_a_failure() {
        // Review Focus 5: a name that resolves to an address with no route
        // (or a closed port) first must not hide the one that answers.
        let closed = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let open = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let got = connect_any(&[closed, open.local_addr().unwrap()], deadline).await;

        assert!(got.is_ok(), "the second address accepts: {got:?}");
    }

    /// What a scripted connect attempt does.
    #[derive(Clone, Copy)]
    enum Step {
        Fail(std::io::ErrorKind),
        Hang,
    }
    use std::io::ErrorKind::{ConnectionRefused, HostUnreachable, NetworkUnreachable, TimedOut};
    use Step::{Fail, Hang};

    /// `connect_any_with` over `steps.len()` TEST-NET addresses (192.0.2.1,
    /// .2, …, port 443), each attempt doing its step instead of connecting.
    async fn scripted(steps: &[Step], within: Duration) -> Result<Duration, DownReason> {
        let plan: Vec<(SocketAddr, Step)> = steps
            .iter()
            .enumerate()
            .map(|(i, &step)| (SocketAddr::from(([192, 0, 2, i as u8 + 1], 443)), step))
            .collect();
        let addrs: Vec<SocketAddr> = plan.iter().map(|(a, _)| *a).collect();
        connect_any_with(&addrs, Instant::now() + within, |addr| {
            let step = plan.iter().find(|(a, _)| *a == addr).unwrap().1;
            async move {
                match step {
                    Fail(kind) => Err(std::io::Error::from(kind)),
                    Hang => std::future::pending::<std::io::Result<tokio::net::TcpStream>>().await,
                }
            }
        })
        .await
    }

    /// The reason for an attempt that failed with `kind`, built from that
    /// error's own text, so no assertion holds a platform's errno.
    fn unreachable_text(kind: std::io::ErrorKind) -> DownReason {
        DownReason::Check(format!("could not connect: {}", std::io::Error::from(kind)))
    }

    #[tokio::test]
    async fn an_address_that_cannot_be_reached_names_itself() {
        let got = scripted(&[Fail(HostUnreachable)], Duration::from_secs(5)).await;

        assert_eq!(got.err(), Some(unreachable_text(HostUnreachable)));
    }

    #[tokio::test]
    async fn the_first_of_two_unreachable_addresses_names_the_reason() {
        let got = scripted(
            &[Fail(HostUnreachable), Fail(NetworkUnreachable)],
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(got.err(), Some(unreachable_text(HostUnreachable)));
    }

    #[tokio::test]
    async fn a_refusal_outranks_an_address_that_cannot_be_reached() {
        let got = scripted(
            &[Fail(ConnectionRefused), Fail(NetworkUnreachable)],
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(got.err(), Some(DownReason::ConnectRefused));
    }

    #[tokio::test]
    async fn a_refusal_outranks_a_timeout() {
        let got = scripted(&[Fail(ConnectionRefused), Hang], Duration::from_millis(300)).await;

        assert_eq!(got.err(), Some(DownReason::ConnectRefused));
    }

    /// Positive control: an address that fails at once never hides one that
    /// timed out, whichever comes first.
    #[tokio::test]
    async fn a_timeout_outranks_an_address_that_cannot_be_reached() {
        let hang_first = scripted(
            &[Hang, Fail(NetworkUnreachable)],
            Duration::from_millis(300),
        )
        .await;
        let hang_last = scripted(
            &[Fail(NetworkUnreachable), Hang],
            Duration::from_millis(300),
        )
        .await;

        assert_eq!(hang_first.err(), Some(DownReason::ConnectTimeout));
        assert_eq!(hang_last.err(), Some(DownReason::ConnectTimeout));
    }

    /// Positive control: the operating system giving up waiting is a
    /// timeout, not "could not connect".
    #[tokio::test]
    async fn an_operating_system_timeout_is_still_a_timeout() {
        let got = scripted(&[Fail(TimedOut)], Duration::from_secs(5)).await;

        assert_eq!(got.err(), Some(DownReason::ConnectTimeout));
    }

    #[test]
    fn applies_only_to_host_targets_with_a_port() {
        let metric = PortMetric;
        assert!(!metric.applies_to(&beacon_core::testing::sample_target()));
        assert!(!metric.applies_to(&host_target("db.internal", None)));
        assert!(metric.applies_to(&host_target("db.internal", Some(5432))));
    }

    #[test]
    fn prepare_rejects_a_malformed_block() {
        let metric = PortMetric;
        let target = host_target("db.internal", Some(5432));
        assert!(metric.prepare(&target).is_ok(), "no block is the defaults");
        let good = with_port_block(
            target.clone(),
            "interval = \"10s\"\ndegraded_above = \"1s\"",
        );
        assert!(metric.prepare(&good).is_ok());

        // A typo'd key would otherwise leave the operator's threshold unset.
        let typo = with_port_block(target.clone(), "degraded_abve = \"1s\"");
        let err = metric.prepare(&typo).expect_err("an unknown key");
        assert!(err.0.contains("network.port"), "{}", err.0);

        let wrong_type = with_port_block(target, "interval = 5");
        let err = metric
            .prepare(&wrong_type)
            .expect_err("a number, not a duration");
        assert!(err.0.contains("network.port"), "{}", err.0);
    }

    #[test]
    fn describe_names_the_port_and_host_when_down() {
        let metric = PortMetric;
        let refused = DownReason::ConnectRefused;
        assert_eq!(
            metric.describe(
                &host_target("db.internal", Some(5432)),
                &facts(AlertChange::Down, Some(&refused), &[])
            ),
            Some("Port 5432 on db.internal: connection refused".to_string())
        );
        // An IPv6 host is bracketed, so the port cannot be read as part of it.
        assert_eq!(
            metric.describe(
                &host_target("[2001:db8::1]", Some(22)),
                &facts(AlertChange::Down, Some(&refused), &[])
            ),
            Some("Port 22 on [2001:db8::1]: connection refused".to_string())
        );
    }

    #[test]
    fn describe_says_the_port_is_open_again_on_recovery() {
        assert_eq!(
            PortMetric.describe(
                &host_target("db.internal", Some(5432)),
                &facts(AlertChange::Recovered, None, &[])
            ),
            Some("Port 5432 on db.internal is open again".to_string())
        );
    }

    #[test]
    fn describe_gives_the_connect_time_when_degraded() {
        let samples = [("connect_ms".to_string(), 812.4)];
        assert_eq!(
            PortMetric.describe(
                &host_target("db.internal", Some(5432)),
                &facts(AlertChange::Degraded, None, &samples)
            ),
            Some("Port 5432 on db.internal is slow to connect (812 ms)".to_string())
        );
    }

    #[test]
    fn describe_says_it_connects_quickly_again_when_improved() {
        assert_eq!(
            PortMetric.describe(
                &host_target("db.internal", Some(5432)),
                &facts(AlertChange::Improved, None, &[])
            ),
            Some("Port 5432 on db.internal connects quickly again".to_string())
        );
    }
}
