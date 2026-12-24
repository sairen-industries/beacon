//! web-vitals' per-target caches hold only targets that still run: an edit
//! replaces a target's client rather than adding one, and `forget` drops a
//! removed target's client and fetch slot.
//!
//! Rationale (spec row 6.5): the plugin's metrics are process-wide and
//! outlive every target restart, so anything they key by target grows with
//! every edit and every removed target unless it is replaced or dropped.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::plugin::{Metric, Plugin};
use beacon_core::testing::sample_target;
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::metrics::perf::PerfMetric;
use beacon_plugin_web_vitals::metrics::uptime::UptimeMetric;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;

#[test]
fn an_edited_timeout_leaves_one_client_for_the_target() {
    let m = UptimeMetric::default();
    let mut t = sample_target();
    m.prepare(&t).unwrap();
    t.timeout = Duration::from_secs(7);
    m.prepare(&t).unwrap();
    assert_eq!(m.cached_targets_for_test(), vec![t.id.clone()]);
}

#[test]
fn uptime_forgets_a_target() {
    let m = UptimeMetric::default();
    let t = sample_target();
    m.prepare(&t).unwrap();
    m.forget(&t.id);
    assert!(
        m.cached_targets_for_test().is_empty(),
        "a forgotten target keeps a client: {:?}",
        m.cached_targets_for_test()
    );
}

/// Control: forgetting is not a tombstone; a re-added target is cached again.
#[test]
fn a_forgotten_target_can_be_prepared_again() {
    let m = UptimeMetric::default();
    let t = sample_target();
    m.prepare(&t).unwrap();
    m.forget(&t.id);
    m.prepare(&t).unwrap();
    assert_eq!(m.cached_targets_for_test(), vec![t.id.clone()]);
}

#[tokio::test]
async fn the_fetcher_forgets_a_slot() {
    let s = TestServer::start(|_| ok(&[], "x")).await;
    let fetcher = Arc::new(Fetcher::default());
    let perf = PerfMetric::new(fetcher.clone());
    let mut t = sample_target();
    t.address = beacon_core::domain::Address::Url(s.url("/"));
    perf.probe(&t).await;
    assert_eq!(fetcher.slot_targets_for_test(), vec![t.id.clone()]);
    perf.forget(&t.id);
    assert!(
        fetcher.slot_targets_for_test().is_empty(),
        "a forgotten target keeps its fetch slot: {:?}",
        fetcher.slot_targets_for_test()
    );
}

#[test]
fn the_plugin_hands_out_the_same_metrics_every_time() {
    let p = WebVitalsPlugin::new();
    let (a, b) = (p.metrics(), p.metrics());
    assert_eq!(a.len(), b.len());
    assert!(
        a.iter().zip(&b).all(|(x, y)| Arc::ptr_eq(x, y)),
        "two metrics() calls built different instances"
    );
}
