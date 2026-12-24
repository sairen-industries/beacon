//! Certificate expiry and chain validity.
//!
//! Rationale: an expired certificate is the most common self-inflicted outage
//! and the most preventable. This metric opens its own TLS connection rather
//! than going through reqwest, because what it needs is the handshake and the
//! peer's certificate chain, not an HTTP response.
//!
//! DNS resolution, TCP connection and the TLS handshake are three distinct
//! steps, each probed and classified separately — the same lesson v0's HTTP
//! collector taught the hard way (see `adding-a-collector.md`): collapsing
//! them into one `Result` loses which layer actually failed, and a customer
//! told "timeout" when the real problem is DNS chases the wrong thing.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use chrono::Utc;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::ConfigVerifierExt;
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use super::net::{connect_tcp_any, deadline_after, peer, Peer, COULD_NOT_CONNECT};
use super::{because, host};

/// Per-target configuration, deserialised from `[target.settings.web-vitals.tls]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TlsConfig {
    /// Days remaining at or below which the certificate is Degraded.
    pub warn_days: i64,
    /// Days remaining at or below which it is Down.
    pub critical_days: i64,
    /// How often to check. Hourly by default: certificates change rarely and
    /// a handshake per 30s against a customer's site is rude.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            warn_days: 14,
            critical_days: 3,
            interval: Duration::from_secs(3600),
        }
    }
}

/// Checks certificate expiry and chain validity.
///
/// Holds only the default config: one `TlsMetric` serves every target, so
/// per-target settings are read from the `Target` on each probe rather than
/// baked in at construction.
#[derive(Debug, Default)]
pub struct TlsMetric {
    defaults: TlsConfig,
}

impl TlsMetric {
    /// This target's config, falling back to defaults.
    ///
    /// A malformed settings block warns and falls back rather than failing the
    /// probe: one operator typo must not stop a certificate being watched.
    fn config_for(&self, target: &Target) -> TlsConfig {
        match target.metric_settings("web-vitals", "tls") {
            Some(value) => match value.clone().try_into() {
                Ok(config) => config,
                Err(e) => {
                    tracing::warn!(
                        target = %target.name,
                        error = %e,
                        "invalid [target.settings.web-vitals.tls]; using defaults"
                    );
                    self.defaults.clone()
                }
            },
            None => self.defaults.clone(),
        }
    }
}

/// A measurement BEACON could not take.
fn unmeasured(reason: String) -> Measurement {
    Measurement {
        outcome: Outcome::Unmeasured { reason },
        latency: None,
        samples: Vec::new(),
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new(
    "days_remaining",
    Unit::Days,
    "Certificate expires in",
)];

#[async_trait]
impl Metric for TlsMetric {
    fn id(&self) -> &str {
        "tls"
    }

    /// The default cadence: an hour, because a handshake per 30s against a
    /// customer's site is rude (see `TlsConfig`'s doc). Per-target overrides
    /// are applied by `crates/beacon/src/wiring.rs::metric_factory_for`, via
    /// `Target::resolve_metric_interval` reading the `interval` key under
    /// `[target.settings.web-vitals.tls]` — not by `config_for`, which this
    /// metric's own `probe()` still calls separately for `warn_days` and
    /// `critical_days`.
    fn interval(&self) -> Duration {
        self.defaults.interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// Plain-http and host targets have no certificate to check.
    fn applies_to(&self, target: &Target) -> bool {
        target.url().is_some_and(|url| url.scheme() == "https")
    }

    /// A host that can never be a TLS server name fails the target at setup,
    /// not as a `Down` on every probe.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        peer(super::url_or_reject(target)?)
            .map(|_| ())
            .map_err(PrepareError)
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let config = self.config_for(target);
        let Some(url) = target.url() else {
            return unmeasured(super::NO_URL.into());
        };
        let (peer, server_name) = match peer(url) {
            Ok(p) => p,
            Err(e) => {
                return unmeasured(format!("{e}; prepare() should have rejected this target"))
            }
        };
        // Loading the trust store is BEACON's own step, not the site's:
        // failing it says nothing about the certificate.
        let client_config = match rustls::ClientConfig::with_platform_verifier() {
            Ok(c) => Arc::new(c),
            Err(e) => return unmeasured(format!("could not load the platform trust store: {e}")),
        };

        let port = url.port_or_known_default().unwrap_or(443);
        match inspect_certificate(target, port, peer, server_name, client_config).await {
            Ok(days) => Measurement {
                outcome: expiry_verdict(days, &config),
                latency: None,
                samples: vec![("days_remaining".into(), days as f64)],
            },
            Err(reason) => Measurement {
                outcome: Outcome::Down { reason },
                latency: None,
                samples: vec![],
            },
        }
    }

    /// Names the certificate; a Degraded headline says how many days are
    /// left, and without a `days_remaining` sample leaves the line to core.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        match facts.change {
            AlertChange::Down => Some(match facts.reason {
                // A connection that could not be made is a failed check:
                // there was no certificate to judge.
                Some(DownReason::Check(m)) if !m.starts_with(COULD_NOT_CONNECT) => {
                    format!("TLS certificate for {host}: {m}")
                }
                Some(DownReason::Tls(d)) => format!("TLS handshake with {host} failed: {d}"),
                reason => because(format!("TLS check for {host} failed"), reason),
            }),
            AlertChange::Recovered => Some(format!("TLS certificate for {host} is valid again")),
            AlertChange::Degraded => facts
                .samples
                .iter()
                .find(|(name, _)| name == "days_remaining")
                .map(|(_, days)| format!("TLS certificate for {host} expires in {days:.0} days")),
            AlertChange::Improved => Some(format!(
                "TLS certificate for {host} is no longer close to expiry"
            )),
        }
    }
}

/// The verdict on a certificate `days` from expiry (negative once expired):
/// Down at or under `critical_days`, Degraded at or under `warn_days`, else
/// Up.
///
/// Down is a failed check, not a TLS failure: the handshake succeeded, and
/// the certificate it presented is what fails. Only handshake, chain and
/// parse failures report [`DownReason::Tls`].
pub(crate) fn expiry_verdict(days: i64, config: &TlsConfig) -> Outcome {
    if days <= config.critical_days {
        let sentence = if days < 0 {
            format!("certificate expired {} days ago", -days)
        } else {
            format!("certificate expires in {days} days")
        };
        Outcome::Down {
            reason: DownReason::Check(sentence),
        }
    } else if days <= config.warn_days {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!("certificate expires in {days} days")),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Resolve (a name only), connect and handshake with `target`'s host,
/// returning days until its leaf certificate expires (negative if already
/// expired).
///
/// Three separately-classified failure points, in order: DNS resolution,
/// TCP connection and the TLS handshake itself. Collapsing any two of these
/// into one generic "connect failed" is exactly the mistake v0 made. An IP
/// literal skips DNS entirely: it is connected to by address. A name's
/// addresses are tried in the resolver's order, sharing one `timeout`,
/// until one accepts the connection; the handshake and the certificate are
/// that address's, and a handshake failure is not retried elsewhere.
async fn inspect_certificate(
    target: &Target,
    port: u16,
    peer: Peer,
    server_name: ServerName<'static>,
    client_config: Arc<rustls::ClientConfig>,
) -> Result<i64, DownReason> {
    let addrs = match peer {
        Peer::Name(host) => resolve(&host, port, target.timeout).await?,
        Peer::Addr(ip) => vec![SocketAddr::new(ip, port)],
    };
    let (tcp, _) = connect_tcp_any(&addrs, deadline_after(target.timeout)).await?;
    let cert_der = handshake(server_name, client_config, tcp, target.timeout).await?;

    days_remaining(&cert_der)
}

/// DNS resolution, isolated so its failure is never confused with a refused
/// or timed-out TCP connection. Every address, in the resolver's order;
/// none is Dns.
async fn resolve(host: &str, port: u16, timeout: Duration) -> Result<Vec<SocketAddr>, DownReason> {
    let lookup = tokio::time::timeout(timeout, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| DownReason::Dns)?
        .map_err(|_| DownReason::Dns)?;

    let addrs: Vec<SocketAddr> = lookup.collect();
    if addrs.is_empty() {
        return Err(DownReason::Dns);
    }
    Ok(addrs)
}

/// Complete the TLS handshake and return the peer leaf certificate's DER
/// bytes.
///
/// `client_config` uses the platform's trust store (via
/// `rustls-platform-verifier`) so a certificate this metric flags as invalid
/// is one a real browser would also reject — not a stricter or looser
/// standard of our own invention. It is loaded by `probe`, not here: failing
/// to load it is BEACON's fault, never the site's.
async fn handshake(
    server_name: ServerName<'static>,
    client_config: Arc<rustls::ClientConfig>,
    tcp: TcpStream,
    timeout: Duration,
) -> Result<Vec<u8>, DownReason> {
    let connector = TlsConnector::from(client_config);

    let tls_stream = tokio::time::timeout(timeout, connector.connect(server_name, tcp))
        .await
        .map_err(|_| DownReason::Tls("handshake timed out".to_string()))?
        .map_err(|e| DownReason::Tls(e.to_string()))?;

    let (_, conn) = tls_stream.get_ref();
    let chain = conn
        .peer_certificates()
        .ok_or_else(|| DownReason::Tls("no peer certificates presented".to_string()))?;
    let leaf = chain
        .first()
        .ok_or_else(|| DownReason::Tls("empty certificate chain".to_string()))?;

    Ok(leaf.as_ref().to_vec())
}

/// Parse the leaf certificate and compute signed days until `not_after`.
///
/// Signed, not clamped at zero: a negative value is what lets the caller
/// distinguish "already expired" from "about to expire," and the `Down`
/// message above reports it verbatim.
fn days_remaining(der: &[u8]) -> Result<i64, DownReason> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|e| DownReason::Tls(format!("could not parse certificate: {e}")))?;

    let not_after = cert.validity().not_after.timestamp();
    let now = Utc::now().timestamp();
    Ok((not_after - now).div_euclid(86_400))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_documented_thresholds() {
        let config = TlsConfig::default();
        assert_eq!(config.warn_days, 14);
        assert_eq!(config.critical_days, 3);
        assert_eq!(config.interval, Duration::from_secs(3600));
    }

    #[test]
    fn config_for_falls_back_to_defaults_on_malformed_settings() {
        use std::collections::BTreeMap;

        let metric = TlsMetric::default();
        let mut settings = BTreeMap::new();
        let mut metric_settings = BTreeMap::new();
        // `warn_days` should be an integer; a string is malformed.
        metric_settings.insert(
            "tls".to_string(),
            toml::Value::try_from(std::collections::BTreeMap::from([(
                "warn_days".to_string(),
                "not-a-number".to_string(),
            )]))
            .unwrap(),
        );
        settings.insert("web-vitals".to_string(), metric_settings);

        let mut target = sample_target();
        target.settings = settings;

        let config = metric.config_for(&target);
        assert_eq!(
            config.warn_days, 14,
            "malformed settings must fall back to defaults"
        );
    }

    #[test]
    fn an_expiring_certificate_is_a_failed_check_not_a_handshake_failure() {
        let config = TlsConfig::default(); // critical_days 3, warn_days 14
        let days = config.critical_days.min(3);
        let outcome = expiry_verdict(days, &config);
        assert_eq!(
            outcome,
            Outcome::Down {
                reason: DownReason::Check(format!("certificate expires in {days} days"))
            }
        );
        assert!(!outcome_text(&outcome).contains("handshake"));
    }

    #[test]
    fn an_expired_certificate_says_how_long_ago() {
        assert_eq!(
            expiry_verdict(10, &TlsConfig::default()),
            Outcome::Degraded {
                status: 0,
                reason: Some("certificate expires in 10 days".to_string())
            }
        );
        let outcome = expiry_verdict(-2, &TlsConfig::default());
        assert_eq!(
            outcome,
            Outcome::Down {
                reason: DownReason::Check("certificate expired 2 days ago".into())
            }
        );
    }

    fn outcome_text(o: &Outcome) -> String {
        match o {
            Outcome::Down { reason } => reason.to_string(),
            other => format!("{other:?}"),
        }
    }

    fn sample_target() -> Target {
        Target {
            id: beacon_core::domain::TargetId("t".into()),
            name: "t".into(),
            address: beacon_core::domain::Address::Url("https://example.com".parse().unwrap()),
            interval: Duration::from_secs(60),
            timeout: Duration::from_secs(10),
            failure_threshold: 3,
            recovery_threshold: 2,
            degraded_threshold: 2,
            alert_cooldown: Duration::from_secs(300),
            remind_every: None,
            settings: Default::default(),
            scope: Default::default(),
        }
    }
}
