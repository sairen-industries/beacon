//! Which metrics a target has is decided by each metric's `applies_to`, and
//! nothing else.
//!
//! Rationale (row 1.3): a plain-http target was probed for TLS every cycle
//! and showed a red TLS badge. The scheduler and `/api/status` must use the
//! same predicate, or the dashboard shows a metric nothing probes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Outcome, Target};
use beacon_core::plugin::{
    applicable_metrics, Analyst, Measurement, Metric, Plugin, Sample, UiManifest,
};
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};

struct HttpsAwarePlugin;

impl Plugin for HttpsAwarePlugin {
    fn id(&self) -> &str {
        "web-vitals"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }])),
            Arc::new(
                ScriptedMetric::new(vec![Outcome::Up { status: 0 }])
                    .with_id("tls")
                    .https_only(),
            ),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// A metric that applies only to plain-http targets: the mirror image of
/// `https_only`, so an https target has a metric it must *not* get.
struct PlainHttpOnlyMetric;

#[async_trait]
impl Metric for PlainHttpOnlyMetric {
    fn id(&self) -> &str {
        "http-redirect"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(3600)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    fn applies_to(&self, target: &Target) -> bool {
        target.url().is_some_and(|u| u.scheme() == "http")
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: Vec::new(),
        }
    }
}

struct PlainHttpPlugin;

impl Plugin for PlainHttpPlugin {
    fn id(&self) -> &str {
        "plain"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(PlainHttpOnlyMetric)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

fn ids(pairs: &[(String, Arc<dyn Metric>)]) -> Vec<String> {
    pairs
        .iter()
        .map(|(p, m)| format!("{p}/{}", m.id()))
        .collect()
}

#[test]
fn a_plain_http_target_has_no_tls_metric() {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(HttpsAwarePlugin)];
    let mut target = sample_target();
    target.address =
        beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    assert_eq!(
        ids(&applicable_metrics(&plugins, &target)),
        vec!["web-vitals/uptime"]
    );
}

/// Both halves of the predicate on one target: the https-only metric is
/// kept (nothing over-filters) and the http-only one is dropped (nothing
/// under-filters), so the result is exactly what `applies_to` says.
#[test]
fn an_https_target_has_both_and_no_http_only_metric() {
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(HttpsAwarePlugin), Arc::new(PlainHttpPlugin)];
    let target = sample_target(); // https://example.com/health
    assert_eq!(
        ids(&applicable_metrics(&plugins, &target)),
        vec!["web-vitals/uptime", "web-vitals/tls"]
    );
}
