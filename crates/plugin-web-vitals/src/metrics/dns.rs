//! DNS: whether the target's name resolves, how fast, with what TTL, and
//! to the addresses the operator expects.
//!
//! Rationale (spec §6, row 2.3): NXDOMAIN, an answer drifting away from the
//! expected address set and slow resolution are each a failure a visitor
//! meets before any HTTP request is made.

use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use hickory_resolver::config::LookupIpStrategy;
use hickory_resolver::TokioResolver;
use serde::Deserialize;

use super::{because, host};

/// Per-target configuration, deserialised from `[target.settings.web-vitals.dns]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DnsConfig {
    /// How often to resolve.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Comma-separated IP addresses the name may resolve to. Empty (the
    /// default) checks no answer against a set.
    pub expected_addresses: String,
    /// Resolve time above which the target is Degraded. Unset by default.
    #[serde(default, with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(300),
            expected_addresses: String::new(),
            degraded_above: None,
        }
    }
}

/// This target's `dns` settings and its parsed expected set.
///
/// Unlike `perf` and `headers`, a malformed block is an error rather than a
/// fallback to defaults: the defaults have no expected set, so falling back
/// would silently stop checking the answer the operator asked about.
fn dns_settings(target: &Target) -> Result<(DnsConfig, Vec<IpAddr>), String> {
    let config: DnsConfig = match target.metric_settings("web-vitals", "dns") {
        Some(value) => value
            .clone()
            .try_into()
            .map_err(|e| format!("invalid [target.settings.web-vitals.dns]: {e}"))?,
        None => DnsConfig::default(),
    };
    let expected = parse_addresses(&config.expected_addresses)?;
    Ok((config, expected))
}

/// Resolves the target's host name through the system resolver
/// configuration.
///
/// One `DnsMetric` serves every target: the resolver is built once, by the
/// first `prepare`, and per-target settings are read on each probe.
#[derive(Default)]
pub struct DnsMetric {
    resolver: OnceLock<TokioResolver>,
}

/// A resolver from the system configuration that asks for A and AAAA and
/// caches nothing, so every probe times a real query and sees a changed
/// answer as soon as the site's DNS serves it.
fn build_resolver() -> Result<TokioResolver, String> {
    let mut builder = TokioResolver::builder_tokio().map_err(|e| e.to_string())?;
    let options = builder.options_mut();
    options.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    options.cache_size = 0;
    builder.build().map_err(|e| e.to_string())
}

/// Why `resolved` breaks the expected set, if it does: any resolved address
/// outside a non-empty `expected` set. Both sets are listed sorted.
pub fn mismatch(resolved: &[IpAddr], expected: &[IpAddr]) -> Option<String> {
    if expected.is_empty() || resolved.iter().all(|a| expected.contains(a)) {
        return None;
    }
    Some(format!(
        "resolved {}, expected {}",
        sorted_list(resolved),
        sorted_list(expected)
    ))
}

/// `addresses` sorted, deduplicated and comma-separated.
fn sorted_list(addresses: &[IpAddr]) -> String {
    let mut sorted = addresses.to_vec();
    sorted.sort();
    sorted.dedup();
    sorted
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A comma-separated address list: entries trimmed, empties skipped, and
/// the first entry that is not an IP address named in the error.
pub fn parse_addresses(list: &str) -> Result<Vec<IpAddr>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry
                .parse()
                .map_err(|_| format!("expected_addresses: {entry:?} is not an IP address"))
        })
        .collect()
}

/// The verdict on one answer: no address is Down(Dns); an address outside
/// the expected set is Down(DnsMismatch), however fast; slower than
/// `degraded_above` is Degraded; otherwise Up.
fn verdict(
    resolved: &[IpAddr],
    expected: &[IpAddr],
    elapsed: Duration,
    degraded_above: Option<Duration>,
) -> Outcome {
    if resolved.is_empty() {
        Outcome::Down {
            reason: DownReason::Dns,
        }
    } else if let Some(reason) = mismatch(resolved, expected) {
        Outcome::Down {
            reason: DownReason::DnsMismatch(reason),
        }
    } else if let Some(limit) = degraded_above.filter(|limit| elapsed > *limit) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!(
                "resolved in {} ms, over the {} limit",
                elapsed.as_millis(),
                humantime_serde::re::humantime::format_duration(limit)
            )),
        }
    } else {
        Outcome::Up { status: 0 }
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
const SAMPLES: &[Sample] = &[
    Sample::new("resolve_ms", Unit::Ms, "Lookup time"),
    Sample::new("ttl_s", Unit::Seconds, "TTL"),
    Sample::new("address_count", Unit::Count, "Addresses"),
];

#[async_trait]
impl Metric for DnsMetric {
    fn id(&self) -> &str {
        "dns"
    }

    /// Five minutes: answers change on the scale of their TTLs, not seconds.
    fn interval(&self) -> Duration {
        DnsConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A URL target whose host is a name: an IP-literal host has no name to
    /// resolve, and a host target is not a website.
    fn applies_to(&self, target: &Target) -> bool {
        matches!(
            target.url().and_then(url::Url::host),
            Some(url::Host::Domain(_))
        )
    }

    /// Rejects bad settings, then builds the shared resolver if no earlier
    /// target has.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        dns_settings(target).map_err(PrepareError)?;
        if self.resolver.get().is_none() {
            let resolver = build_resolver().map_err(|e| {
                PrepareError(format!("could not load the system DNS configuration: {e}"))
            })?;
            // A concurrent prepare may have set it first; either will do.
            let _ = self.resolver.set(resolver);
        }
        Ok(())
    }

    /// Looks up A and AAAA under the target's timeout. An error, an empty
    /// answer or a timeout is Down(Dns), as in `uptime` and `tls`: either
    /// way visitors cannot resolve the site as BEACON sees it.
    async fn probe(&self, target: &Target) -> Measurement {
        let (config, expected) = match dns_settings(target) {
            Ok(settings) => settings,
            Err(e) => {
                return unmeasured(format!("{e}; prepare() should have rejected this target"))
            }
        };
        let Some(resolver) = self.resolver.get() else {
            return unmeasured("no DNS resolver: prepare() was not called".to_string());
        };
        let Some(url::Host::Domain(host)) = target.url().and_then(url::Url::host) else {
            return unmeasured(
                "the target has no host name; applies_to() should have excluded it".to_string(),
            );
        };

        let started = Instant::now();
        let answer = tokio::time::timeout(target.timeout, resolver.lookup_ip(host)).await;
        let elapsed = started.elapsed();
        let Ok(Ok(lookup)) = answer else {
            return Measurement {
                outcome: Outcome::Down {
                    reason: DownReason::Dns,
                },
                latency: None,
                samples: Vec::new(),
            };
        };

        let addresses: Vec<IpAddr> = lookup.iter().collect();
        let mut samples = vec![("resolve_ms".to_string(), elapsed.as_secs_f64() * 1000.0)];
        if let Some(ttl) = lookup.as_lookup().answers().iter().map(|r| r.ttl).min() {
            samples.push(("ttl_s".to_string(), f64::from(ttl)));
        }
        samples.push(("address_count".to_string(), addresses.len() as f64));

        Measurement {
            outcome: verdict(&addresses, &expected, elapsed, config.degraded_above),
            latency: None,
            samples,
        }
    }

    /// Names DNS for Down and its recovery; a slow answer is left to core's
    /// line, which already names the metric.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        match facts.change {
            AlertChange::Down => Some(because(format!("DNS for {host} failed"), facts.reason)),
            AlertChange::Recovered => Some(format!("DNS for {host} resolves again")),
            AlertChange::Degraded | AlertChange::Improved => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::net::IpAddr;

    use beacon_core::domain::DownReason;

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    /// `sample_target` with `[target.settings.web-vitals.dns]` set to `dns`.
    fn target_with(dns: toml::Value) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.settings.insert(
            "web-vitals".to_string(),
            BTreeMap::from([("dns".to_string(), dns)]),
        );
        t
    }

    #[test]
    fn an_answer_inside_the_expected_set_is_not_a_mismatch() {
        assert_eq!(
            mismatch(
                &ips(&["198.51.100.4"]),
                &ips(&["198.51.100.4", "198.51.100.5"])
            ),
            None
        );
    }

    #[test]
    fn any_address_outside_the_expected_set_is_a_mismatch_listing_both_sorted() {
        let got = mismatch(
            &ips(&["203.0.113.9", "198.51.100.4"]),
            &ips(&["198.51.100.4"]),
        )
        .expect("a mismatch");
        assert_eq!(
            got,
            "resolved 198.51.100.4, 203.0.113.9, expected 198.51.100.4"
        );
    }

    #[test]
    fn no_expected_set_means_no_mismatch() {
        assert_eq!(mismatch(&ips(&["203.0.113.9"]), &[]), None);
    }

    #[test]
    fn expected_addresses_must_all_parse() {
        assert_eq!(
            parse_addresses(" 198.51.100.4, 2001:db8::1 ").unwrap(),
            ips(&["198.51.100.4", "2001:db8::1"])
        );
        assert!(parse_addresses("198.51.100.4, not-an-ip")
            .unwrap_err()
            .contains("not-an-ip"));
    }

    #[test]
    fn dns_applies_only_to_named_hosts() {
        let metric = DnsMetric::default();
        let mut t = beacon_core::testing::sample_target();
        assert!(metric.applies_to(&t));
        t.address = beacon_core::domain::Address::Url("https://10.0.0.5/".parse().unwrap());
        assert!(!metric.applies_to(&t));
        t.address = beacon_core::domain::Address::Url("https://[2001:db8::1]/".parse().unwrap());
        assert!(!metric.applies_to(&t));
    }

    #[test]
    fn an_empty_answer_is_down_dns_and_a_mismatch_is_down_even_when_slow() {
        let expected = ips(&["198.51.100.4"]);
        let slow = Duration::from_millis(900);
        let budget = Some(Duration::from_millis(100));
        assert_eq!(
            verdict(&[], &expected, Duration::ZERO, None),
            Outcome::Down {
                reason: DownReason::Dns
            }
        );
        assert_eq!(
            verdict(&ips(&["203.0.113.9"]), &expected, slow, budget),
            Outcome::Down {
                reason: DownReason::DnsMismatch(
                    "resolved 203.0.113.9, expected 198.51.100.4".into()
                )
            }
        );
    }

    #[test]
    fn a_matching_answer_is_degraded_only_over_degraded_above() {
        let expected = ips(&["198.51.100.4"]);
        let budget = Some(Duration::from_millis(100));
        assert_eq!(
            verdict(&expected, &expected, Duration::from_millis(900), budget),
            Outcome::Degraded {
                status: 0,
                reason: Some("resolved in 900 ms, over the 100ms limit".to_string())
            }
        );
        assert_eq!(
            verdict(&expected, &expected, Duration::from_millis(50), budget),
            Outcome::Up { status: 0 }
        );
        assert_eq!(
            verdict(&expected, &[], Duration::from_secs(9), None),
            Outcome::Up { status: 0 }
        );
    }

    #[test]
    fn prepare_rejects_a_bad_expected_address_or_a_malformed_block() {
        let metric = DnsMetric::default();
        let bad_entry = target_with(toml::Value::Table(toml::map::Map::from_iter([(
            "expected_addresses".to_string(),
            toml::Value::String("198.51.100.4, not-an-ip".into()),
        )])));
        let err = metric.prepare(&bad_entry).expect_err("a bad address");
        assert!(err.0.contains("not-an-ip"), "{}", err.0);

        // A list instead of the comma-separated string: falling back to
        // defaults here would silently drop the expected set.
        let malformed = target_with(toml::Value::Table(toml::map::Map::from_iter([(
            "expected_addresses".to_string(),
            toml::Value::Array(vec![toml::Value::String("198.51.100.4".into())]),
        )])));
        let err = metric.prepare(&malformed).expect_err("a malformed block");
        assert!(err.0.contains("web-vitals.dns"), "{}", err.0);
    }

    #[tokio::test]
    async fn a_probe_without_prepare_is_unmeasured() {
        let metric = DnsMetric::default();
        let got = metric.probe(&beacon_core::testing::sample_target()).await;
        assert!(
            matches!(got.outcome, Outcome::Unmeasured { .. }),
            "{:?}",
            got.outcome
        );
    }
}
