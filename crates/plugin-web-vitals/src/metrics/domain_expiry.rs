//! Domain registration expiry, read from the registry over RDAP.
//!
//! Rationale (spec §3): a missed renewal takes everything on a domain
//! offline at once (site, mail, API), and `tls` cannot see it coming: it
//! watches the certificate, not the registration behind it. So this metric
//! asks the registry, through the [`Rdap`] client, when the registration
//! expires, and warns with the same Degraded-then-Down shape as `tls`. It
//! is on by default for every target whose host is a domain name of at
//! least two labels, except a name under a suffix no public registry holds
//! (`nas.home`, `printer.local`, `ha.home.arpa`): there it applies only
//! when the target's block names a `domain` (ruling 2026-11-12).
//!
//! What the registry cannot tell is kept quiet: a TLD with no RDAP service,
//! or a registry that publishes no expiry date, is Skipped (ruling
//! 2026-09-26), so a `.de` target reads "not checked" with the reason and
//! never alerts. What goes wrong on BEACON's side or a third party's (no
//! bootstrap, a registry timeout, 429 or 5xx, unreadable JSON, a walk that
//! found nothing) is Unmeasured, never the customer's outage. Only the
//! registry's own answer is a finding: an expiry inside the thresholds, or
//! a 404 for a domain the operator named. The metric never contacts the
//! target itself.

use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::rdap::{Lookup, Rdap, RdapError};
use super::{because, host};

/// `[target.settings.web-vitals.domain_expiry]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DomainExpiryConfig {
    /// Days left at or below which the registration is Degraded.
    pub warn_days: i64,
    /// Days left at or below which it is Down.
    pub critical_days: i64,
    /// How often to check. Daily by default: a registration's expiry moves
    /// only on renewal, and registries rate-limit.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// The registered domain, skipping the walk.
    pub domain: Option<String>,
}

impl Default for DomainExpiryConfig {
    fn default() -> Self {
        Self {
            warn_days: 30,
            critical_days: 7,
            interval: Duration::from_secs(24 * 60 * 60),
            domain: None,
        }
    }
}

/// This target's settings: `Ok(None)` with no block, `Err` naming
/// `web-vitals.domain_expiry` when the block does not parse.
fn settings(target: &Target) -> Result<Option<DomainExpiryConfig>, String> {
    target
        .metric_settings("web-vitals", "domain_expiry")
        .map(|value| {
            value
                .clone()
                .try_into()
                .map_err(|e| format!("invalid [target.settings.web-vitals.domain_expiry]: {e}"))
        })
        .transpose()
}

/// Whether `name`, with one trailing dot removed, has at least two labels
/// and no empty one: something a registry could hold.
fn multi_label(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    let labels: Vec<&str> = name.split('.').collect();
    labels.len() >= 2 && labels.iter().all(|l| !l.is_empty())
}

/// Suffixes no public registry holds names under: reserved for special use
/// (RFC 2606, 6761, 6762, 7686, 8375, 9476), reserved or never delegated by
/// ICANN (`internal`, `home`, `corp`), or in common private use (`lan`).
const NO_REGISTRY_SUFFIXES: [&str; 12] = [
    "alt",
    "corp",
    "example",
    "home",
    "home.arpa",
    "internal",
    "invalid",
    "lan",
    "local",
    "localhost",
    "onion",
    "test",
];

/// Whether `host`, lowercased and with one trailing dot removed, is a listed
/// suffix or ends in `.` plus one. Whole labels only: `homelab.com` and
/// `home.example.com` are not under `home`.
fn has_no_registry(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    NO_REGISTRY_SUFFIXES.iter().any(|suffix| {
        host == *suffix
            || host
                .strip_suffix(suffix)
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// Whether the target's block sets `domain`, or does not parse (so that
/// `prepare` refuses it).
fn names_a_domain(target: &Target) -> bool {
    match settings(target) {
        Ok(config) => config.is_some_and(|c| c.domain.is_some()),
        Err(_) => true,
    }
}

/// The target URL's host when it is a domain name (not an IP literal).
fn domain_host(target: &Target) -> Option<&str> {
    match target.url().and_then(url::Url::host) {
        Some(url::Host::Domain(name)) => Some(name),
        _ => None,
    }
}

/// Down at or under `critical_days` (expired included), Degraded at or
/// under `warn_days`, else Up.
///
/// Down is a failed check: the registry answered, and what it said is the
/// finding. The domain name is safe to put in the reason; the URL is not.
pub fn expiry_verdict(domain: &str, days: i64, config: &DomainExpiryConfig) -> Outcome {
    if days <= config.critical_days {
        let sentence = if days < 0 {
            format!("domain {domain} expired {} days ago", -days)
        } else {
            format!("domain {domain} expires in {days} days")
        };
        Outcome::Down {
            reason: DownReason::Check(sentence),
        }
    } else if days <= config.warn_days {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!("domain {domain} expires in {days} days")),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Whole days from `now` until `at`, rounded down (toward less time left)
/// and negative once expired, as `tls` counts a certificate's.
fn days_left(at: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    (at - now).num_seconds().div_euclid(86_400)
}

/// A measurement with no samples and no latency.
fn bare(outcome: Outcome) -> Measurement {
    Measurement {
        outcome,
        latency: None,
        samples: Vec::new(),
    }
}

/// Watches each target's domain registration for its expiry.
///
/// One `DomainExpiryMetric` serves every target: per-target settings are
/// read from the `Target` on each probe, and the [`Rdap`] client's caches
/// (the bootstrap, each target's registered domain) are shared.
pub struct DomainExpiryMetric {
    rdap: Rdap,
}

impl DomainExpiryMetric {
    /// `bootstrap` is IANA's DNS bootstrap file
    /// ([`IANA_BOOTSTRAP`](super::rdap::IANA_BOOTSTRAP)) in the product,
    /// a loopback fake in tests. It is not an operator setting.
    pub fn new(bootstrap: url::Url) -> Self {
        Self {
            rdap: Rdap::new(bootstrap),
        }
    }
}

/// By hand: the RDAP client holds a reqwest client and caches.
impl std::fmt::Debug for DomainExpiryMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DomainExpiryMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new(
    "days_remaining",
    Unit::Days,
    "Domain expires in",
)];

#[async_trait]
impl Metric for DomainExpiryMetric {
    fn id(&self) -> &str {
        "domain_expiry"
    }

    /// The default cadence, a day. A per-target `interval` override is
    /// applied by the metric factory through `Target::resolve_metric_interval`.
    fn interval(&self) -> Duration {
        DomainExpiryConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// On by default, with no settings block: any URL target whose host is a
    /// domain name of at least two labels. An IP literal or a single-label
    /// name (`localhost`, `localhost.`) has no registration to watch, and
    /// neither has a name under a suffix no public registry holds
    /// ([`NO_REGISTRY_SUFFIXES`]): such a target is checked only when its
    /// block names a `domain`. A block that does not parse applies, so that
    /// `prepare` refuses it loudly.
    fn applies_to(&self, target: &Target) -> bool {
        domain_host(target).is_some_and(|host| {
            multi_label(host) && (!has_no_registry(host) || names_a_domain(target))
        })
    }

    /// Rejects a block that does not parse, and a `domain` that is not a
    /// name of at least two labels, naming `web-vitals.domain_expiry`.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        let config = settings(target).map_err(PrepareError)?;
        match config.and_then(|c| c.domain) {
            Some(domain) if !multi_label(domain.trim()) => Err(PrepareError(format!(
                "invalid [target.settings.web-vitals.domain_expiry]: domain \"{domain}\" \
                 is not a registered name with at least two labels"
            ))),
            _ => Ok(()),
        }
    }

    /// Asks the registry, then: an expiry is judged against the
    /// thresholds; no RDAP service or no published expiry is Skipped; a
    /// named domain the registry does not know is Down; a walk that found
    /// nothing, or any failure on BEACON's side or the registry's, is
    /// Unmeasured.
    async fn probe(&self, target: &Target) -> Measurement {
        let config = match settings(target) {
            Ok(config) => config.unwrap_or_default(),
            Err(e) => {
                return bare(Outcome::Unmeasured {
                    reason: format!("{e}; prepare() should have rejected this target"),
                })
            }
        };
        let Some(host) = domain_host(target) else {
            return bare(Outcome::Unmeasured {
                reason: "the target's host is not a domain name; applies_to() should have \
                         excluded it"
                    .to_string(),
            });
        };
        let named = config.domain.as_deref().map(str::trim);
        let lookup = self
            .rdap
            .lookup(&target.id, host, named, target.timeout)
            .await;
        match lookup {
            Ok(Lookup::Expires { domain, at }) => {
                let days = days_left(at, Utc::now());
                Measurement {
                    outcome: expiry_verdict(&domain, days, &config),
                    latency: None,
                    samples: vec![("days_remaining".into(), days as f64)],
                }
            }
            Ok(Lookup::NoExpiry { .. }) => bare(Outcome::Skipped {
                reason: "the registry does not publish an expiry date".to_string(),
            }),
            Ok(Lookup::NoService { tld }) => bare(Outcome::Skipped {
                reason: format!("no RDAP service for .{tld}"),
            }),
            Ok(Lookup::NotRegistered { domain }) => bare(Outcome::Down {
                reason: DownReason::Check(format!("domain {domain} has no registration")),
            }),
            Ok(Lookup::NotFound) => bare(Outcome::Unmeasured {
                reason: format!(
                    "no RDAP registration found for {host}; set domain to the registered name"
                ),
            }),
            Err(RdapError(r)) => bare(Outcome::Unmeasured {
                reason: format!("RDAP lookup failed: {r}"),
            }),
        }
    }

    /// Names the registered domain: the one the walk found, else the one
    /// the operator named, else the host. A Degraded headline says how
    /// many days are left, and without a `days_remaining` sample leaves the
    /// line to core.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let domain = self
            .rdap
            .cached_domain(&target.id)
            .or_else(|| {
                settings(target)
                    .ok()
                    .flatten()
                    .and_then(|c| c.domain)
                    .map(|d| d.trim().to_string())
            })
            .unwrap_or_else(|| host(target));
        match facts.change {
            AlertChange::Down => Some(match facts.reason {
                Some(DownReason::Check(m)) => format!("Domain {domain}: {m}"),
                reason => because(format!("Domain check for {domain} failed"), reason),
            }),
            AlertChange::Degraded => facts
                .samples
                .iter()
                .find(|(name, _)| name == "days_remaining")
                .map(|(_, days)| format!("Domain {domain} expires in {days:.0} days")),
            AlertChange::Recovered => Some(format!("Domain {domain} registration is valid again")),
            AlertChange::Improved => Some(format!("Domain {domain} is no longer close to expiry")),
        }
    }

    /// Drop this target's cached registered domain.
    fn forget(&self, target: &TargetId) {
        self.rdap.forget(target);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use beacon_core::domain::DownReason;

    use super::*;

    fn metric() -> DomainExpiryMetric {
        DomainExpiryMetric::new(url::Url::parse(super::super::rdap::IANA_BOOTSTRAP).unwrap())
    }

    fn at(url: &str) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.address = beacon_core::domain::Address::Url(url.parse().unwrap());
        t
    }

    /// `sample_target` with `[target.settings.web-vitals.domain_expiry]`
    /// parsed from `block` (TOML).
    fn with_block(block: &str) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.settings.insert(
            "web-vitals".to_string(),
            BTreeMap::from([("domain_expiry".to_string(), toml::from_str(block).unwrap())]),
        );
        t
    }

    /// A target at `url` whose domain_expiry block is parsed from `block`.
    fn at_with_block(url: &str, block: &str) -> Target {
        let mut t = with_block(block);
        t.address = beacon_core::domain::Address::Url(url.parse().unwrap());
        t
    }

    /// Ruling 1: a name under a suffix no public registry holds has no
    /// registration to watch, so the check does not apply to it.
    #[test]
    fn does_not_apply_to_names_no_registry_holds() {
        let m = metric();
        for suffix in [
            "alt",
            "corp",
            "example",
            "home",
            "home.arpa",
            "internal",
            "invalid",
            "lan",
            "local",
            "localhost",
            "onion",
            "test",
        ] {
            let url = format!("https://nas.{suffix}/");
            assert!(!m.applies_to(&at(&url)), "{url}");
        }
        for url in [
            "https://nas.home./",
            "https://a.b.home.arpa/",
            "https://NAS.HOME/",
        ] {
            assert!(!m.applies_to(&at(url)), "{url}");
        }
    }

    /// Review Focus 2: a label that equals a listed suffix but is not the
    /// last, or a name that merely starts or ends with one, still applies.
    #[test]
    fn names_that_only_look_private_still_apply() {
        let m = metric();
        for url in [
            "https://homelab.com/",
            "https://home.example.com/",
            "https://test.io/",
            "https://local.example.org/",
            "https://example.com/",
            "https://arpa.example.net/",
        ] {
            assert!(m.applies_to(&at(url)), "{url}");
        }
    }

    /// Review Focus 1: `domain` is the operator's override, and a block
    /// that does not parse must still reach `prepare` to be refused.
    #[test]
    fn a_named_domain_or_a_broken_block_still_applies() {
        let m = metric();

        let named = at_with_block("https://nas.home/", "domain = \"example.co.uk\"");
        assert!(m.applies_to(&named));
        assert!(m.prepare(&named).is_ok());

        let broken = at_with_block("https://nas.home/", "warn_dayz = 3");
        assert!(m.applies_to(&broken));
        let err = m.prepare(&broken).unwrap_err().0;
        assert!(err.contains("web-vitals.domain_expiry"), "{err}");

        let thresholds_only = at_with_block("https://nas.home/", "warn_days = 45");
        assert!(
            !m.applies_to(&thresholds_only),
            "a block without domain does not turn the check on for nas.home"
        );
    }

    #[test]
    fn verdict_boundaries_match_tls() {
        let config = DomainExpiryConfig::default(); // warn 30, critical 7
        let verdict = |days| expiry_verdict("example.test", days, &config);
        assert_eq!(verdict(31), Outcome::Up { status: 0 });
        assert_eq!(
            verdict(30),
            Outcome::Degraded {
                status: 0,
                reason: Some("domain example.test expires in 30 days".to_string())
            }
        );
        assert_eq!(
            verdict(8),
            Outcome::Degraded {
                status: 0,
                reason: Some("domain example.test expires in 8 days".to_string())
            }
        );
        assert_eq!(
            verdict(7),
            Outcome::Down {
                reason: DownReason::Check("domain example.test expires in 7 days".into())
            }
        );
        assert_eq!(
            verdict(-3),
            Outcome::Down {
                reason: DownReason::Check("domain example.test expired 3 days ago".into())
            }
        );
    }

    /// Review Focus 3: a trailing dot is not a label, so `localhost.` is a
    /// single-label name and does not apply.
    #[test]
    fn applies_only_to_multi_label_names() {
        let m = metric();
        for (url, applies) in [
            ("https://example.com/", true),
            ("https://www.example.com./", true),
            ("http://127.0.0.1/", false),
            ("http://[::1]/", false),
            ("http://localhost/", false),
            ("http://localhost./", false),
        ] {
            assert_eq!(m.applies_to(&at(url)), applies, "{url}");
        }
    }

    #[test]
    fn prepare_rejects_a_bad_block_or_domain() {
        let m = metric();
        assert!(m.prepare(&beacon_core::testing::sample_target()).is_ok());
        assert!(m.prepare(&with_block("domain = \"example.com\"")).is_ok());

        for block in [
            "domain = \"com\"",
            "warn_days = \"x\"",
            "warn_days = 30\nwarn_dayz = 20",
        ] {
            let err = m.prepare(&with_block(block)).unwrap_err().0;
            assert!(err.contains("web-vitals.domain_expiry"), "{block}: {err}");
        }
    }

    /// Whole days, rounded toward less time left: 20.5 days out is 20, and
    /// half a day past expiry is already a day gone.
    #[test]
    fn days_round_toward_less_time_left() {
        let now = chrono::Utc::now();
        let hours = chrono::Duration::hours;
        assert_eq!(days_left(now + hours(20 * 24 + 12), now), 20);
        assert_eq!(days_left(now + hours(12), now), 0);
        assert_eq!(days_left(now - hours(12), now), -1);
        assert_eq!(days_left(now - hours(3 * 24), now), -3);
    }
}
