//! Connection steps shared by metrics that make their own connections: where
//! to connect for a URL, and a classified TCP connect to every address a
//! name resolved to.
//!
//! Rationale: `tls` and the measured fetch both open their own sockets, and
//! both must tell a refused connection from a timed-out one. One copy of
//! each step keeps that classification from drifting between them. Both
//! try every resolved address in order, as `uptime`'s HTTP client does, so
//! an address BEACON cannot reach (an IPv6 address with no IPv6 route) does
//! not hide one it can. The target's `timeout` is one deadline shared
//! between the addresses, never one per address. An address that fails at
//! once never hides what another address answered.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use beacon_core::domain::DownReason;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;

/// Where to connect and what name to verify, from the target URL.
///
/// `url.host()` rather than `host_str()`: for an IPv6 literal `host_str()`
/// keeps the brackets (`"[::1]"`), which neither DNS nor `ServerName` accept,
/// so an IPv6 target was reported as a DNS failure.
pub(crate) enum Peer {
    Name(String),
    Addr(std::net::IpAddr),
}

pub(crate) fn peer(url: &url::Url) -> Result<(Peer, ServerName<'static>), String> {
    match url.host() {
        Some(url::Host::Domain(d)) => ServerName::try_from(d.to_string())
            .map(|name| (Peer::Name(d.to_string()), name))
            .map_err(|e| format!("{d} is not a valid TLS server name: {e}")),
        Some(url::Host::Ipv4(a)) => Ok((
            Peer::Addr(a.into()),
            ServerName::IpAddress(std::net::IpAddr::from(a).into()),
        )),
        Some(url::Host::Ipv6(a)) => Ok((
            Peer::Addr(a.into()),
            ServerName::IpAddress(std::net::IpAddr::from(a).into()),
        )),
        None => Err("the target URL has no host".into()),
    }
}

/// Far enough ahead to stand for "no deadline" when `now + timeout`
/// overflows.
const FAR_FUTURE: Duration = Duration::from_secs(86400 * 365 * 30);

/// The instant `timeout` from now, or a far-future one when that overflows
/// (a copy of plugin-network's `port::deadline_after`: the plugins do not
/// depend on each other).
pub(crate) fn deadline_after(timeout: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(timeout).unwrap_or_else(|| now + FAR_FUTURE)
}

/// Connect to each of `addrs` in order until one accepts, before `deadline`.
/// Returns the stream and how long the attempt that succeeded took.
///
/// Before each attempt the time left to `deadline` is divided equally among
/// the addresses not yet tried, so one address gets all of it, an address
/// that never answers does not use up the next one's share, and time a
/// fast failure leaves unused rolls forward. The total never passes
/// `deadline`.
///
/// One attempt that fails is ConnectRefused when refused, and
/// ConnectTimeout when the operating system gave up waiting or its share
/// ran out. Any other error is `could not connect: ` and the operating
/// system's words for it, such as `No route to host (os error 113)`.
///
/// When every address fails, a refusal outranks a timeout and a timeout
/// outranks a failure that came at once, because an address that fails at
/// once (no IPv6 route) may say only that BEACON's own network cannot
/// reach it. Among failures of the same kind the first address's wins. No
/// address at all is Dns. plugin-network's `port` follows the same rule.
pub(crate) async fn connect_tcp_any(
    addrs: &[SocketAddr],
    deadline: tokio::time::Instant,
) -> Result<(TcpStream, Duration), DownReason> {
    connect_any_with(addrs, deadline, TcpStream::connect).await
}

/// `connect_tcp_any` over a given connect function, so a test can script a
/// slow failure. Production passes `TcpStream::connect`.
async fn connect_any_with<F, Fut>(
    addrs: &[SocketAddr],
    deadline: tokio::time::Instant,
    mut connect: F,
) -> Result<(TcpStream, Duration), DownReason>
where
    F: FnMut(SocketAddr) -> Fut,
    Fut: Future<Output = std::io::Result<TcpStream>>,
{
    let mut kept: Option<DownReason> = None;
    for (tried, &addr) in addrs.iter().enumerate() {
        let started = tokio::time::Instant::now();
        let left = deadline.saturating_duration_since(started);
        if left.is_zero() {
            keep_stronger(&mut kept, DownReason::ConnectTimeout);
            return Err(kept.unwrap_or(DownReason::ConnectTimeout));
        }
        let not_yet_tried = u32::try_from(addrs.len() - tried).unwrap_or(u32::MAX);
        let share = started + left / not_yet_tried;
        match tokio::time::timeout_at(share, connect(addr)).await {
            Ok(Ok(stream)) => return Ok((stream, started.elapsed())),
            Ok(Err(e)) => keep_stronger(&mut kept, attempt_failure(&e)),
            Err(_) => keep_stronger(&mut kept, DownReason::ConnectTimeout),
        }
    }
    Err(kept.unwrap_or(DownReason::Dns))
}

/// What a connect failure that is neither a refusal nor a timeout starts
/// with. `tls`'s headline reads it to tell such a failure from a
/// certificate verdict.
pub(crate) const COULD_NOT_CONNECT: &str = "could not connect: ";

/// A connect failure that is neither a refusal nor a timeout, in the
/// operating system's words: `could not connect: No route to host (os
/// error 113)`. The host plugin's wording; `uptime` builds its own with
/// this too.
pub(crate) fn could_not_connect(detail: &dyn std::fmt::Display) -> DownReason {
    DownReason::Check(format!("{COULD_NOT_CONNECT}{detail}"))
}

/// One failed attempt: `ConnectionRefused` is ConnectRefused, `TimedOut`
/// is ConnectTimeout, anything else `could_not_connect(e)`. An `io::Error`
/// from a connect to a resolved address names no address, host or URL.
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
/// one already kept (the earlier address).
fn keep_stronger(kept: &mut Option<DownReason>, new: DownReason) {
    match kept {
        Some(old) if rank(old) >= rank(&new) => {}
        _ => *kept = Some(new),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Duration;

    use beacon_core::domain::DownReason;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::Instant;

    use super::*;

    /// The address of a loopback listener bound and dropped: nothing
    /// listens there, so a connect is refused.
    async fn closed() -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    }

    #[tokio::test]
    async fn the_next_address_is_tried_after_a_refusal() {
        let closed = closed().await;
        let open = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let open = open.local_addr().unwrap();

        let got = connect_tcp_any(&[closed, open], Instant::now() + Duration::from_secs(5)).await;

        let (stream, _) = got.expect("the second address accepts");
        assert_eq!(stream.peer_addr().unwrap(), open);
    }

    /// Ruling 4: the connect time is the attempt that succeeded, not the
    /// time since the first, failed one started.
    #[tokio::test]
    async fn the_connect_time_is_the_successful_attempts() {
        let slow = closed().await;
        let open = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let open = open.local_addr().unwrap();
        let started = Instant::now();

        let got = connect_any_with(
            &[slow, open],
            Instant::now() + Duration::from_secs(5),
            |addr| async move {
                if addr == slow {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    Err(std::io::ErrorKind::ConnectionRefused.into())
                } else {
                    TcpStream::connect(addr).await
                }
            },
        )
        .await;

        let whole = started.elapsed();
        let (_, connect) = got.expect("the second address accepts");
        assert!(whole >= Duration::from_millis(80), "{whole:?}");
        assert!(connect < Duration::from_millis(80), "{connect:?}");
    }

    /// Ruling A: a first address that never answers gets only its share of
    /// the deadline, so the second is still tried, about half-way through.
    #[tokio::test]
    async fn a_first_address_that_hangs_leaves_the_second_its_share() {
        let hangs = closed().await;
        let open = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let open = open.local_addr().unwrap();
        let started = Instant::now();

        let got = connect_any_with(
            &[hangs, open],
            Instant::now() + Duration::from_secs(2),
            |addr| async move {
                if addr == hangs {
                    std::future::pending().await
                } else {
                    TcpStream::connect(addr).await
                }
            },
        )
        .await;

        let whole = started.elapsed();
        let (stream, _) = got.expect("the second address is tried and accepts");
        assert_eq!(stream.peer_addr().unwrap(), open);
        assert!(
            (Duration::from_millis(900)..Duration::from_millis(1500)).contains(&whole),
            "the first address had half the deadline: {whole:?}"
        );
    }

    #[tokio::test]
    async fn every_address_refusing_is_refused() {
        let (a, b) = (closed().await, closed().await);

        let got = connect_tcp_any(&[a, b], Instant::now() + Duration::from_secs(5)).await;

        assert_eq!(got.err(), Some(DownReason::ConnectRefused));
    }

    #[tokio::test]
    async fn no_address_is_dns() {
        let got = connect_tcp_any(&[], Instant::now() + Duration::from_secs(5)).await;

        assert_eq!(got.err(), Some(DownReason::Dns));
    }

    /// Review Focus 3: two addresses that hang share one deadline; the
    /// total is never one timeout per address. Scripted, so it no longer
    /// depends on how this machine's network treats an address.
    #[tokio::test]
    async fn two_addresses_that_hang_share_one_deadline() {
        let started = Instant::now();

        let got = scripted(&[Hang, Hang], Duration::from_millis(300)).await;

        assert_eq!(got.err(), Some(DownReason::ConnectTimeout));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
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
    async fn scripted(
        steps: &[Step],
        within: Duration,
    ) -> Result<(TcpStream, Duration), DownReason> {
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
                    Hang => std::future::pending::<std::io::Result<TcpStream>>().await,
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

    /// Review Focus 1 (positive control): an address that fails at once
    /// never hides one that timed out, whichever comes first.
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

    /// Review Focus 2 (positive control): the operating system giving up
    /// waiting is a timeout, not "could not connect".
    #[tokio::test]
    async fn an_operating_system_timeout_is_still_a_timeout() {
        let got = scripted(&[Fail(TimedOut)], Duration::from_secs(5)).await;

        assert_eq!(got.err(), Some(DownReason::ConnectTimeout));
    }
}
