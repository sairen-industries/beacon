//! Resolving a host target's host into socket addresses.
//!
//! Rationale: a host target names a machine as `url::Host`, already parsed,
//! so an IP literal (including a bracketed IPv6 one) is used as is and
//! never sent to DNS, where brackets would fail to resolve and report
//! BEACON's parsing as the host's outage. A name goes to the system
//! resolver (`getaddrinfo`, through tokio), which honours `/etc/hosts` and
//! the operator's search domains as every other tool on the machine does.
//! Every address comes back, in resolver order, so a caller can try the
//! next when one fails.

use std::net::{IpAddr, SocketAddr};

/// Every address `host` names, in resolver order, with `port` (0 for ping).
/// An IP host is returned as is. Err(()) when a name resolves to nothing.
///
/// The error carries nothing because there is one: the name resolved to
/// no address, whether the lookup failed or answered empty. Callers report
/// it as `DownReason::Dns`, and bound the call with their own deadline.
#[allow(clippy::result_unit_err)]
pub async fn resolve(host: &url::Host, port: u16) -> Result<Vec<SocketAddr>, ()> {
    match host {
        url::Host::Ipv4(ip) => Ok(vec![SocketAddr::new(IpAddr::V4(*ip), port)]),
        url::Host::Ipv6(ip) => Ok(vec![SocketAddr::new(IpAddr::V6(*ip), port)]),
        url::Host::Domain(name) => {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), port))
                .await
                .map_err(|_| ())?
                .collect();
            if addrs.is_empty() {
                Err(())
            } else {
                Ok(addrs)
            }
        }
    }
}
