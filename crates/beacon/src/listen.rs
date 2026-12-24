//! Where the API listens, and where the health check looks for it.
//!
//! Rationale (row 7.2): port 8080 was hardcoded, and it collided with a local
//! SSH tunnel during verification. Explicit addresses are allowed, but an
//! address reachable from the network with no token is refused: that would
//! expose unauthenticated config-write endpoints.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The API port when no `--listen` address is given.
pub const DEFAULT_PORT: u16 = 8080;

/// The address to bind: `listen` if given, otherwise today's default. With a
/// token that default is all interfaces; without one, loopback only.
///
/// Refuses a non-loopback `listen` without a token: every `/api/*` route,
/// config writes included, would be reachable unauthenticated.
pub fn bind_addr(listen: Option<SocketAddr>, has_token: bool) -> Result<SocketAddr, String> {
    match listen {
        None if has_token => Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            DEFAULT_PORT,
        )),
        None => Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            DEFAULT_PORT,
        )),
        Some(addr) if has_token || addr.ip().is_loopback() => Ok(addr),
        Some(addr) => Err(format!(
            "refusing to listen on {addr} without an API token: set BEACON_API_TOKEN, \
             or set BEACON_LISTEN (--listen) to a loopback address"
        )),
    }
}

/// The API token as configured: `None` when unset, empty or only whitespace.
/// The value itself is never trimmed.
///
/// `BEACON_API_TOKEN=` (a compose `${BEACON_API_TOKEN}` left unset) arrives
/// as `Some("")`. Counting that as a token would bind every interface behind
/// a credential that a request with no `Authorization` header also presents.
pub fn configured_token(raw: Option<String>) -> Option<String> {
    raw.filter(|token| !token.trim().is_empty())
}

/// Where `--health-check` looks for the API: loopback, in the listen
/// address's family, on its port. The check runs inside the daemon's own
/// container, so loopback reaches a daemon bound to a wildcard (`0.0.0.0`,
/// `[::]`) or loopback address. It does not reach one bound to a specific
/// non-loopback IP such as `172.17.0.2:9000`, so a container needs a wildcard
/// or loopback address for its health check to pass. The container
/// `HEALTHCHECK` runs `beacon --health-check` with only the environment, so it
/// follows `BEACON_LISTEN`, never a `--listen` passed as a container argument.
pub fn health_check_addr(listen: Option<SocketAddr>) -> SocketAddr {
    match listen {
        None => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_PORT),
        Some(SocketAddr::V4(a)) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), a.port()),
        Some(SocketAddr::V6(a)) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), a.port()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn unset_keeps_todays_defaults() {
        assert_eq!(bind_addr(None, true).unwrap(), addr("0.0.0.0:8080"));
        assert_eq!(bind_addr(None, false).unwrap(), addr("127.0.0.1:8080"));
    }

    #[test]
    fn an_explicit_address_is_used() {
        assert_eq!(
            bind_addr(Some(addr("0.0.0.0:9000")), true).unwrap(),
            addr("0.0.0.0:9000")
        );
        assert_eq!(
            bind_addr(Some(addr("127.0.0.1:9000")), false).unwrap(),
            addr("127.0.0.1:9000")
        );
        assert_eq!(
            bind_addr(Some(addr("[::1]:9000")), false).unwrap(),
            addr("[::1]:9000")
        );
    }

    #[test]
    fn a_network_address_without_a_token_is_refused() {
        for a in ["0.0.0.0:9000", "[::]:9000", "192.168.1.10:9000"] {
            let err = bind_addr(Some(addr(a)), false).expect_err(a);
            assert!(
                err.contains("BEACON_API_TOKEN") && err.contains("BEACON_LISTEN"),
                "{a}: {err}"
            );
        }
    }

    #[test]
    fn an_empty_or_blank_token_counts_as_unset() {
        assert_eq!(configured_token(None), None);
        assert_eq!(configured_token(Some(String::new())), None);
        assert_eq!(configured_token(Some("  ".into())), None);
        assert_eq!(
            configured_token(Some("s3cret".into())),
            Some("s3cret".into())
        );
        assert_eq!(
            configured_token(Some(" s3cret ".into())),
            Some(" s3cret ".into())
        );
    }

    #[test]
    fn the_health_check_dials_loopback_on_the_listen_port() {
        assert_eq!(health_check_addr(None), addr("127.0.0.1:8080"));
        assert_eq!(
            health_check_addr(Some(addr("0.0.0.0:9000"))),
            addr("127.0.0.1:9000")
        );
        assert_eq!(
            health_check_addr(Some(addr("[::]:9000"))),
            addr("[::1]:9000")
        );
        assert_eq!(
            health_check_addr(Some(addr("[::1]:9000"))),
            addr("[::1]:9000")
        );
    }
}
