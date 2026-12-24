//! ICMP echo ("ping") over an unprivileged datagram socket.
//!
//! Rationale: a raw ICMP socket needs `CAP_NET_RAW`, which the shipped
//! image (distroless, `nonroot`) does not have and should not be given. A
//! datagram ICMP socket (`SOCK_DGRAM` with `IPPROTO_ICMP` or
//! `IPPROTO_ICMPV6`) needs no capability: macOS always allows it, and
//! Linux allows it for the groups in `net.ipv4.ping_group_range`, which
//! Docker and systemd distributions open to every group. Where the OS
//! refuses it anyway, that is BEACON's limit, never the host's outage, so
//! the error is [`IcmpError::NotPermitted`] and names the sysctl.
//!
//! Hand-rolled over `socket2` because an echo request is 8 header bytes
//! and a payload: a ping crate would add a dependency, and most assume a
//! raw socket.
//!
//! The platforms differ in what the socket shows:
//! - Linux rewrites the echo identifier to the socket's own and hands back
//!   an IPv4 reply as the ICMP message alone;
//! - macOS keeps the identifier and hands back an IPv4 reply behind its IP
//!   header, and delivers every echo reply on the machine to every such
//!   socket, another pinger's included.
//!
//! So the identifier is never trusted: it is sent as 0 and ignored. A
//! reply counts only when its sequence was sent in this run and its
//! payload carries this run's random token, which no other pinger (or
//! another of BEACON's own targets) can echo back by chance.
//!
//! Unix only: the socket is driven through tokio's `AsyncFd`.

use std::hash::BuildHasher;
use std::io::{ErrorKind, Read};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::time::Instant;

use super::port::FAR_FUTURE;

/// Why no ping could be sent: BEACON's side, never the host's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IcmpError {
    /// The OS refused to open an unprivileged ICMP socket (EACCES, EPERM,
    /// EPROTONOSUPPORT).
    NotPermitted(String),
    /// Any other socket error.
    Other(String),
}

/// What an operator reads when the OS refuses the socket.
const NOT_PERMITTED: &str =
    "ICMP is not permitted for BEACON's group; see net.ipv4.ping_group_range";

/// `EPROTONOSUPPORT`: the kernel has no datagram ICMP. Named here because
/// `std::io::ErrorKind` has no kind for it, and `libc` is not a dependency.
/// 93 on Linux (x86 and ARM), 43 on macOS and the BSDs.
#[cfg(target_os = "linux")]
const EPROTONOSUPPORT: i32 = 93;
#[cfg(not(target_os = "linux"))]
const EPROTONOSUPPORT: i32 = 43;

/// `EHOSTDOWN`: macOS and the BSDs return it from `sendto` once ARP for an
/// on-link address has failed, and keep returning it while the ARP entry
/// is in its reject state. `std::io::ErrorKind` has no kind for it
/// (`Uncategorized`). 112 on Linux (x86 and ARM), 64 on macOS and the BSDs.
#[cfg(target_os = "linux")]
const EHOSTDOWN: i32 = 112;
#[cfg(not(target_os = "linux"))]
const EHOSTDOWN: i32 = 64;

/// `EACCES` and `EPERM` (both `PermissionDenied`) and `EPROTONOSUPPORT`
/// are the OS refusing an unprivileged ICMP socket; anything else is
/// another fault on BEACON's side.
impl From<std::io::Error> for IcmpError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(EPROTONOSUPPORT) {
            IcmpError::NotPermitted(format!("{NOT_PERMITTED} ({e})"))
        } else {
            IcmpError::Other(e.to_string())
        }
    }
}

/// The result of one ping run.
#[derive(Debug, Clone, PartialEq)]
pub struct PingRun {
    /// Echo requests sent.
    pub sent: u32,
    /// The round trip of each request answered, at most one per request.
    pub rtts: Vec<Duration>,
}

/// Opens the datagram ICMP socket for `addr`'s family. A seam so tests can
/// force NotPermitted.
pub trait Opener: Send + Sync {
    fn open(&self, addr: &IpAddr) -> Result<socket2::Socket, IcmpError>;
}

/// The OS's datagram ICMP socket: ICMPv4 for an IPv4 address, ICMPv6 for
/// an IPv6 one.
#[derive(Debug, Default)]
pub struct SystemOpener;

impl Opener for SystemOpener {
    fn open(&self, addr: &IpAddr) -> Result<socket2::Socket, IcmpError> {
        let (domain, protocol) = match addr {
            IpAddr::V4(_) => (Domain::IPV4, Protocol::ICMPV4),
            IpAddr::V6(_) => (Domain::IPV6, Protocol::ICMPV6),
        };
        Ok(Socket::new(domain, Type::DGRAM, Some(protocol))?)
    }
}

/// The gap between echo requests: `ping`'s own default is a second, but a
/// probe of five must finish well inside a 30-second interval.
const SPACING: Duration = Duration::from_millis(200);

/// Send `count` echo requests to `addr` 200 ms apart and collect replies
/// until `deadline` after the first send.
///
/// Returns early once every request has been sent and answered. No
/// request is sent after the deadline, so `sent` can fall short of
/// `count` when the deadline is shorter than the requests' spacing. A send
/// or receive the network rejects as unreachable counts as a request with
/// no reply: that is the host's side. Any other socket error ends the run
/// as an [`IcmpError`]: BEACON's side.
pub async fn ping(
    opener: &dyn Opener,
    addr: IpAddr,
    count: u32,
    deadline: Duration,
) -> Result<PingRun, IcmpError> {
    let v6 = addr.is_ipv6();
    let socket = opener.open(&addr)?;
    socket.set_nonblocking(true)?;
    let socket = AsyncFd::new(socket)?;
    let to = SockAddr::from(SocketAddr::new(addr, 0));
    let token = run_token();
    // Sequences are 1..=count in 16 bits.
    let count = count.min(u32::from(u16::MAX));

    let start = Instant::now();
    let end = start
        .checked_add(deadline)
        .unwrap_or_else(|| start + FAR_FUTURE);
    let mut next_send = start;
    // Index i holds sequence i + 1.
    let mut payloads: Vec<[u8; 16]> = Vec::new();
    let mut sent_at: Vec<Instant> = Vec::new();
    let mut rtts: Vec<Option<Duration>> = Vec::new();

    loop {
        let sent = payloads.len() as u32;
        let answered = rtts.iter().flatten().count() as u32;
        if sent == count && answered == count {
            break;
        }
        let may_send = sent < count && next_send < end;
        tokio::select! {
            _ = tokio::time::sleep_until(end) => break,
            _ = tokio::time::sleep_until(next_send), if may_send => {
                let seq = (sent + 1) as u16;
                let now = Instant::now();
                let payload = payload(token, now - start);
                let packet = echo_request(v6, seq, &payload);
                payloads.push(payload);
                sent_at.push(now);
                rtts.push(None);
                next_send += SPACING;
                match socket
                    .async_io(Interest::WRITABLE, |s| s.send_to(&packet, &to))
                    .await
                {
                    Ok(_) => {}
                    Err(e) if unreachable(&e) => {}
                    Err(e) => return Err(send_error(e)),
                }
            }
            got = socket.async_io(Interest::READABLE, |s| {
                let mut buf = [0u8; 1500];
                let mut reader: &Socket = s;
                let n = reader.read(&mut buf)?;
                Ok((buf, n))
            }) => {
                let received = Instant::now();
                let (buf, n) = match got {
                    Ok(got) => got,
                    Err(e) if unreachable(&e) => continue,
                    Err(e) => return Err(e.into()),
                };
                let expected = |seq: u16| index(seq).and_then(|i| payloads.get(i).copied());
                if let Some(i) = match_reply(v6, &buf[..n], &expected).and_then(index) {
                    if let (Some(slot @ None), Some(at)) = (rtts.get_mut(i), sent_at.get(i)) {
                        *slot = Some(received - *at);
                    }
                }
            }
        }
    }

    Ok(PingRun {
        sent: payloads.len() as u32,
        rtts: rtts.into_iter().flatten().collect(),
    })
}

/// A send error that is not the host being unreachable: BEACON's side.
/// The socket is already open, so a permission error is the OS refusing
/// this packet (Linux's EACCES for a broadcast address, a local firewall's
/// EPERM), not `ping_group_range`: it is never [`IcmpError::NotPermitted`].
fn send_error(e: std::io::Error) -> IcmpError {
    if e.kind() == ErrorKind::PermissionDenied {
        IcmpError::Other(format!("the OS refused the echo request: {e}"))
    } else {
        IcmpError::Other(e.to_string())
    }
}

/// The slot of sequence `seq`, which is `seq - 1`; sequence 0 is never sent.
fn index(seq: u16) -> Option<usize> {
    seq.checked_sub(1).map(usize::from)
}

/// The network saying the host cannot be reached: a lost ping, not a fault
/// of BEACON's socket. `EHOSTDOWN` is named by number, since std leaves it
/// `Uncategorized`.
fn unreachable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::ConnectionRefused
    ) || e.raw_os_error() == Some(EHOSTDOWN)
}

/// Eight bytes no other run shares: std's per-process random hasher keys,
/// fresh for every `RandomState`, over the time. Not a secret, only a
/// label no other pinger will echo back by chance, so no `rand` dependency.
fn run_token() -> [u8; 8] {
    std::collections::hash_map::RandomState::new()
        .hash_one((std::time::SystemTime::now(), std::process::id()))
        .to_be_bytes()
}

/// A request's payload: the run token, then the send offset in µs.
fn payload(token: [u8; 8], offset: Duration) -> [u8; 16] {
    let micros = u64::try_from(offset.as_micros()).unwrap_or(u64::MAX);
    let mut p = [0u8; 16];
    p[..8].copy_from_slice(&token);
    p[8..].copy_from_slice(&micros.to_be_bytes());
    p
}

/// An echo request: type 8 (v4) / 128 (v6), code 0, id 0, `seq`, and
/// `payload`. The checksum is set for v4; v6's is the kernel's.
pub fn echo_request(v6: bool, seq: u16, payload: &[u8; 16]) -> Vec<u8> {
    let kind = if v6 { 128 } else { 8 };
    let mut packet = vec![kind, 0, 0, 0, 0, 0];
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(payload);
    if !v6 {
        let sum = checksum(&packet);
        packet[2..4].copy_from_slice(&sum.to_be_bytes());
    }
    packet
}

/// The Internet checksum (RFC 1071): the one's complement of the
/// one's-complement sum of the 16-bit words, an odd byte padded with zero.
fn checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = bytes
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)])))
        .sum();
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// The sequence number of an echo reply whose payload equals `payload`
/// for that sequence, or None for anything else.
///
/// `expected(seq)` is the payload this run sent with `seq`, or None when
/// it sent no such sequence. An IPv4 packet whose first nibble is 4 has
/// its IP header skipped (macOS): an echo reply starts with type 0, so a
/// first nibble of 4 can only be an IP header's version.
pub fn match_reply(
    v6: bool,
    packet: &[u8],
    expected: &dyn Fn(u16) -> Option<[u8; 16]>,
) -> Option<u16> {
    let icmp = match packet.first() {
        Some(first) if !v6 && first >> 4 == 4 => {
            let header = usize::from(first & 0x0F) * 4;
            if header < 20 {
                return None;
            }
            packet.get(header..)?
        }
        _ => packet,
    };
    let reply_type = if v6 { 129 } else { 0 };
    if icmp.len() < 8 + 16 || icmp[0] != reply_type || icmp[1] != 0 {
        return None;
    }
    let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
    let want = expected(seq)?;
    (icmp[8..24] == want).then_some(seq)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const PAYLOAD: [u8; 16] = [0x41; 16];

    /// An echo reply as Linux hands it over a datagram socket: the ICMP
    /// message alone. `kind` is 0 (v4 reply), 129 (v6 reply) or anything
    /// else to build a foreign message.
    fn reply(kind: u8, seq: u16, payload: &[u8; 16]) -> Vec<u8> {
        let mut p = vec![kind, 0, 0, 0, 0x12, 0x34];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(payload);
        p
    }

    /// The same reply as macOS hands it: behind a 20-byte IPv4 header
    /// (version 4, IHL 5, protocol 1).
    fn behind_ipv4_header(icmp: &[u8]) -> Vec<u8> {
        let total = (20 + icmp.len()) as u16;
        let mut p = vec![0x45, 0];
        p.extend_from_slice(&total.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 0, 64, 1, 0, 0, 127, 0, 0, 1, 127, 0, 0, 1]);
        p.extend_from_slice(icmp);
        p
    }

    /// This run sent sequence 7 with `PAYLOAD`, and nothing else.
    fn sent_seven(seq: u16) -> Option<[u8; 16]> {
        (seq == 7).then_some(PAYLOAD)
    }

    #[test]
    fn echo_request_v4_matches_a_known_vector() {
        // Type 8, code 0, checksum, identifier 0, sequence 1, then sixteen
        // 0x41 bytes. The checksum by hand: the one's-complement sum of the
        // 16-bit words with the checksum field zero is
        //   0x0800 (type, code) + 0x0000 (id) + 0x0001 (seq)
        //   + 8 * 0x4141 (payload) = 0x0801 + 0x20A08 = 0x21209,
        // folded: 0x1209 + 0x2 = 0x120B, and complemented: 0xEDF4.
        let mut expected = vec![0x08, 0x00, 0xED, 0xF4, 0x00, 0x00, 0x00, 0x01];
        expected.extend_from_slice(&[0x41; 16]);

        assert_eq!(echo_request(false, 1, &PAYLOAD), expected);
    }

    #[test]
    fn echo_request_v6_leaves_the_checksum_to_the_kernel() {
        // Type 128; the kernel fills an ICMPv6 checksum, which covers a
        // pseudo-header this side of the socket cannot see.
        let mut expected = vec![128, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02];
        expected.extend_from_slice(&[0x41; 16]);

        assert_eq!(echo_request(true, 0x0102, &PAYLOAD), expected);
    }

    #[test]
    fn match_reply_skips_an_ipv4_header() {
        let icmp = reply(0, 7, &PAYLOAD);
        // Linux: the ICMP message alone.
        assert_eq!(match_reply(false, &icmp, &sent_seven), Some(7));
        // macOS: behind the IPv4 header.
        assert_eq!(
            match_reply(false, &behind_ipv4_header(&icmp), &sent_seven),
            Some(7)
        );
        // ICMPv6: never a header, and the reply type is 129.
        assert_eq!(
            match_reply(true, &reply(129, 7, &PAYLOAD), &sent_seven),
            Some(7)
        );
    }

    #[test]
    fn a_foreign_reply_is_not_counted() {
        // Review Focus 4. Control: this probe's own reply counts, so each
        // None below is the reply being foreign, not matching never working.
        assert_eq!(
            match_reply(false, &reply(0, 7, &PAYLOAD), &sent_seven),
            Some(7)
        );

        // Another pinger's run token: the right sequence, the wrong payload.
        let mut foreign = PAYLOAD;
        foreign[0] ^= 0xFF;
        assert_eq!(
            match_reply(false, &reply(0, 7, &foreign), &sent_seven),
            None
        );
        // A sequence this run never sent, with our payload.
        assert_eq!(
            match_reply(false, &reply(0, 8, &PAYLOAD), &sent_seven),
            None
        );
        // Not an echo reply: an echo request (type 8), or a v4 reply type
        // read as v6.
        assert_eq!(
            match_reply(false, &reply(8, 7, &PAYLOAD), &sent_seven),
            None
        );
        assert_eq!(match_reply(true, &reply(0, 7, &PAYLOAD), &sent_seven), None);
        // Truncated: the payload cut short.
        let short = reply(0, 7, &PAYLOAD);
        assert_eq!(
            match_reply(false, &short[..short.len() - 1], &sent_seven),
            None
        );
        assert_eq!(match_reply(false, &[], &sent_seven), None);
    }

    #[test]
    fn a_host_that_is_down_is_a_lost_ping_not_a_socket_fault() {
        // Controls: the kinds std already names are the host's side.
        for kind in [
            ErrorKind::HostUnreachable,
            ErrorKind::NetworkUnreachable,
            ErrorKind::ConnectionRefused,
        ] {
            assert!(unreachable(&std::io::Error::from(kind)), "{kind:?}");
        }
        // EHOSTDOWN, which std leaves Uncategorized: an on-link host that
        // does not answer ARP (a powered-off router or printer on BEACON's
        // own subnet) is Down, not Unmeasured.
        let down = std::io::Error::from_raw_os_error(EHOSTDOWN);
        assert!(unreachable(&down), "{:?}: {down}", down.kind());
        // BEACON's own faults are not the host's.
        assert!(!unreachable(&std::io::Error::from(
            ErrorKind::PermissionDenied
        )));
        assert!(!unreachable(&std::io::Error::from(ErrorKind::OutOfMemory)));
    }

    #[test]
    fn a_refused_send_does_not_name_the_socket_sysctl() {
        // The socket is already open, so ping_group_range is fine: a send
        // EACCES (Linux, a broadcast address) or EPERM (a local firewall's
        // OUTPUT drop) is the OS refusing this packet.
        for errno in [13, 1] {
            match send_error(std::io::Error::from_raw_os_error(errno)) {
                IcmpError::Other(m) => {
                    assert!(
                        m.starts_with("the OS refused the echo request: "),
                        "{errno}: {m}"
                    );
                    assert!(!m.contains("ping_group_range"), "{errno}: {m}");
                }
                other => panic!("errno {errno}: {other:?}"),
            }
        }
        // Any other send error keeps the OS's own words.
        let e = std::io::Error::from(ErrorKind::OutOfMemory);
        let text = e.to_string();
        assert_eq!(send_error(e), IcmpError::Other(text));
    }

    #[test]
    fn a_refused_socket_is_not_permitted_and_names_the_sysctl() {
        // EACCES and EPERM are 13 and 1 on Linux and macOS alike.
        for errno in [13, 1, EPROTONOSUPPORT] {
            match IcmpError::from(std::io::Error::from_raw_os_error(errno)) {
                IcmpError::NotPermitted(m) => {
                    assert!(m.contains("net.ipv4.ping_group_range"), "{errno}: {m}")
                }
                other => panic!("errno {errno}: {other:?}"),
            }
        }
        // Any other error is BEACON's too, but not a permission to grant.
        assert!(matches!(
            IcmpError::from(std::io::Error::from(std::io::ErrorKind::OutOfMemory)),
            IcmpError::Other(_)
        ));
    }
}
