//! BEACON web vitals plugin: uptime, TLS, performance, security headers,
//! DNS, page content and domain registration expiry.
//!
//! Rationale: these metrics belong in one plugin because they describe one
//! thing — whether a website is healthy — and because an intelligence layer
//! that correlates them needs to see them together.

pub mod intelligence;
pub mod metrics;
#[cfg(any(test, feature = "test-util"))]
pub mod test_server;
pub mod ui;

use std::sync::Arc;

use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};

/// Uptime, TLS, performance, security headers, DNS, page content and
/// domain registration expiry.
///
/// Builds its metrics once, in [`WebVitalsPlugin::with_rdap_bootstrap`]
/// (which [`WebVitalsPlugin::new`] calls), and hands the same
/// instances out on every [`Plugin::metrics`] call: the metrics cache per
/// target (uptime's clients, the shared fetch slots), and the supervisor's
/// `Metric::forget` must reach the instances that hold those caches.
pub struct WebVitalsPlugin {
    // The caching metrics by their concrete types, so tests can read their
    // caches. Test-only: a shipped build reads only `metrics`.
    #[cfg(any(test, feature = "test-util"))]
    uptime: Arc<metrics::uptime::UptimeMetric>,
    #[cfg(any(test, feature = "test-util"))]
    fetcher: Arc<metrics::fetch::Fetcher>,
    metrics: Vec<Arc<dyn Metric>>,
}

impl WebVitalsPlugin {
    /// The production plugin: domain_expiry asks IANA's bootstrap.
    pub fn new() -> Self {
        match url::Url::parse(metrics::rdap::IANA_BOOTSTRAP) {
            Ok(bootstrap) => Self::with_rdap_bootstrap(bootstrap),
            // A constant: `plugin_id_is_web_vitals` builds it on every test run.
            Err(e) => unreachable!("IANA_BOOTSTRAP is not a URL: {e}"),
        }
    }

    /// The plugin with domain_expiry reading its RDAP bootstrap from
    /// `bootstrap`. Tests pass a loopback fake.
    pub fn with_rdap_bootstrap(bootstrap: url::Url) -> Self {
        let uptime = Arc::new(metrics::uptime::UptimeMetric::default());
        // One fetcher per plugin: perf, headers and content share it, so a
        // cycle asks each target's site once (spec §2, row 2.5).
        let fetcher = Arc::new(metrics::fetch::Fetcher::default());
        let metrics: Vec<Arc<dyn Metric>> = vec![
            uptime.clone(),
            Arc::new(metrics::tls::TlsMetric::default()),
            Arc::new(metrics::perf::PerfMetric::new(fetcher.clone())),
            Arc::new(metrics::headers::HeadersMetric::new(fetcher.clone())),
            Arc::new(metrics::dns::DnsMetric::default()),
            Arc::new(metrics::content::ContentMetric::new(fetcher.clone())),
            Arc::new(metrics::domain_expiry::DomainExpiryMetric::new(bootstrap)),
        ];
        Self {
            #[cfg(any(test, feature = "test-util"))]
            uptime,
            #[cfg(any(test, feature = "test-util"))]
            fetcher,
            metrics,
        }
    }
}

impl Default for WebVitalsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

/// By hand: `dyn Metric` is not `Debug`.
impl std::fmt::Debug for WebVitalsPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebVitalsPlugin").finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "test-util"))]
impl WebVitalsPlugin {
    /// Every target id uptime's clients or the shared fetch slots still
    /// hold, sorted, deduped. Not domain_expiry's RDAP domain cache: that
    /// cache's `forget` is pinned in `rdap_finds_the_registration`
    /// (`forget_drops_the_cached_domain`) and `domain_expiry_reads_the_registration`
    /// (`forget_then_probe_walks_again`).
    pub fn cached_targets_for_test(&self) -> Vec<beacon_core::domain::TargetId> {
        let mut ids = self.uptime.cached_targets_for_test();
        ids.extend(self.fetcher.slot_targets_for_test());
        ids.sort();
        ids.dedup();
        ids
    }
}

impl Plugin for WebVitalsPlugin {
    fn id(&self) -> &str {
        "web-vitals"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        self.metrics.clone()
    }

    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(intelligence::baseline::BaselineAnalyst::default())]
    }

    fn ui(&self) -> UiManifest {
        ui::manifest::manifest()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn plugin_id_is_web_vitals() {
        assert_eq!(WebVitalsPlugin::new().id(), "web-vitals");
    }

    #[test]
    fn plugin_declares_its_metrics() {
        let plugin = WebVitalsPlugin::new();
        let metrics = plugin.metrics();
        let ids: Vec<&str> = metrics.iter().map(|m| m.id()).collect();
        assert_eq!(
            ids,
            vec![
                "uptime",
                "tls",
                "perf",
                "headers",
                "dns",
                "content",
                "domain_expiry"
            ]
        );
    }

    /// content judges the plugin's shared fetch: its probe leaves the
    /// target's slot in the fetcher perf and headers use, not in one of its
    /// own.
    #[tokio::test]
    async fn content_shares_the_plugins_fetcher() {
        use std::collections::BTreeMap;

        use beacon_core::domain::Outcome;

        use crate::test_server::{ok, TestServer};

        let s = TestServer::start(|_| ok(&[], "<h1>Welcome</h1>")).await;
        // A loopback bootstrap nothing here asks: this test probes content only.
        let plugin = WebVitalsPlugin::with_rdap_bootstrap(s.url("/unused/dns.json"));
        let mut t = beacon_core::testing::sample_target();
        t.address = beacon_core::domain::Address::Url(s.url("/"));
        t.settings.insert(
            "web-vitals".to_string(),
            BTreeMap::from([(
                "content".to_string(),
                toml::from_str("expect = \"welcome\"").unwrap(),
            )]),
        );
        let content = plugin.metrics().into_iter().find(|m| m.id() == "content");
        assert!(content.is_some(), "the plugin registers no content metric");
        let content = content.unwrap();
        assert_eq!(content.probe(&t).await.outcome, Outcome::Up { status: 200 });
        assert_eq!(plugin.cached_targets_for_test(), vec![t.id.clone()]);
    }

    fn host_target() -> beacon_core::domain::Target {
        let mut t = beacon_core::testing::sample_target();
        t.address = beacon_core::domain::Address::Host {
            host: url::Host::Domain("db.internal".to_string()),
            port: Some(5432),
        };
        t
    }

    /// A host has no web page: no web-vitals metric runs on it, whatever
    /// its settings say.
    #[test]
    fn no_web_vitals_metric_applies_to_a_host_target() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let registry = beacon_core::plugin::build_registry(&plugins);
        let mut target = host_target();
        target.settings.insert(
            "web-vitals".to_string(),
            std::collections::BTreeMap::from([(
                "content".to_string(),
                toml::from_str("expect = \"welcome\"").unwrap(),
            )]),
        );
        let applicable: Vec<String> = beacon_core::plugin::applicable(&registry, &target)
            .iter()
            .map(|(_, m)| m.id().to_string())
            .collect();
        assert!(applicable.is_empty(), "{applicable:?}");
    }

    /// A heartbeat target has no web page either: no web-vitals metric runs
    /// on it, whatever its settings say.
    #[test]
    fn no_web_vitals_metric_applies_to_a_heartbeat_target() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let registry = beacon_core::plugin::build_registry(&plugins);
        let mut target = beacon_core::testing::sample_target();
        target.address = beacon_core::domain::Address::Heartbeat {
            token: beacon_core::domain::HeartbeatToken::parse(&"a".repeat(22)).unwrap(),
        };
        target.settings.insert(
            "web-vitals".to_string(),
            std::collections::BTreeMap::from([(
                "content".to_string(),
                toml::from_str("expect = \"welcome\"").unwrap(),
            )]),
        );
        let applicable: Vec<String> = beacon_core::plugin::applicable(&registry, &target)
            .iter()
            .map(|(_, m)| m.id().to_string())
            .collect();
        assert!(applicable.is_empty(), "{applicable:?}");
    }

    /// A mis-wired call (a host target prepared for a URL metric) fails
    /// loudly at setup rather than probing nothing.
    #[test]
    fn every_web_vitals_prepare_rejects_a_host_target() {
        let target = host_target();
        for metric in WebVitalsPlugin::new().metrics() {
            assert!(
                metric.prepare(&target).is_err(),
                "{} prepared a host target",
                metric.id()
            );
        }
    }

    #[test]
    fn plugin_declares_the_baseline_analyst() {
        let plugin = WebVitalsPlugin::new();
        let intelligence = plugin.intelligence();
        let ids: Vec<&str> = intelligence.iter().map(|a| a.id()).collect();
        assert_eq!(ids, vec!["baseline"]);
    }

    #[test]
    fn analyst_inputs_are_satisfied_by_declared_metrics() {
        let plugin = WebVitalsPlugin::new();
        assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());
    }
}
