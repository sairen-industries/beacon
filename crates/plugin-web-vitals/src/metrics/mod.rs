//! Metrics this plugin provides.
//!
//! Rationale: uptime, TLS, performance, security headers, DNS, page
//! content and domain registration are grouped here as one module because
//! all of them watch the same target URL: its site, or (for
//! `domain_expiry`) the registration of its host name.

pub mod content;
pub mod dns;
pub mod domain_expiry;
pub mod fetch;
pub mod headers;
pub mod net;
pub mod perf;
pub mod rdap;
pub mod tls;
pub mod uptime;

use beacon_core::domain::{DownReason, Target};
use beacon_core::plugin::PrepareError;

/// The name an alert headline gives a target: its URL's host for standard
/// DNS URLs on default ports, `"{name} ({host}:{port})"` when a non-default
/// port is configured, `"{name} ({host})"` for IP-addressed targets whose name
/// differs from the IP, or the target's configured name when it has no URL or
/// the URL has no host.
fn host(target: &Target) -> String {
    let Some(url) = target.url() else {
        return target.name.clone();
    };
    let Some(host) = url.host_str() else {
        return target.name.clone();
    };
    if let Some(port) = url.port() {
        return format!("{} ({host}:{port})", target.name);
    }
    let is_ip = matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
    if is_ip && target.name != host {
        return format!("{} ({host})", target.name);
    }
    host.to_string()
}

/// Why a URL-only probe has nothing to measure: `applies_to` excludes a
/// target with no URL and `prepare` rejects one, so this is unreachable
/// unless the wiring is wrong, and then it is BEACON's fault (Unmeasured).
const NO_URL: &str = "prepare() should have rejected a target with no URL";

/// The target's URL, or the `prepare` error for a target that has none,
/// so a mis-wired call fails loudly at setup.
fn url_or_reject(target: &Target) -> Result<&url::Url, PrepareError> {
    target.url().ok_or_else(|| {
        PrepareError(format!(
            "web-vitals measures URLs; this is a {} target",
            target.address.kind()
        ))
    })
}

/// `head` followed by `: {reason}` when there is a reason to give.
fn because(head: String, reason: Option<&DownReason>) -> String {
    match reason {
        Some(reason) => format!("{head}: {reason}"),
        None => head,
    }
}
