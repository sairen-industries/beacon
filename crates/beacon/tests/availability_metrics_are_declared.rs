//! Exactly the metrics that say whether a target is there at all declare
//! themselves availability checks.
//!
//! Rationale (cause verifier, slice 20): diagnosis starts only on a Down from
//! an availability metric, and the analysts' outage window opens and closes
//! on those metrics alone. A metric wrongly left out means a real outage is
//! never diagnosed and is learned from; one wrongly put in means a slow page
//! or an expiring certificate is treated as the target being gone. The set is
//! pinned here so adding or dropping one is a reviewed change.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use beacon_core::plugin::build_registry;
use beacon_daemon::wiring::{load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};

/// Every `(plugin, metric)` the registry builds, with its declaration.
fn declarations() -> Vec<((String, String), bool)> {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    build_registry(&plugins)
        .into_iter()
        .flat_map(|(plugin, metrics)| {
            metrics
                .into_iter()
                .map(move |m| ((plugin.clone(), m.id().to_string()), m.is_availability()))
        })
        .collect()
}

fn pair(plugin: &str, metric: &str) -> (String, String) {
    (plugin.to_string(), metric.to_string())
}

#[test]
fn availability_metrics_are_exactly_uptime_port_ping_and_service() {
    let declared = declarations();
    let availability: BTreeSet<(String, String)> = declared
        .iter()
        .filter(|(_, is)| *is)
        .map(|(key, _)| key.clone())
        .collect();
    let expected: BTreeSet<(String, String)> = [
        pair("web-vitals", "uptime"),
        pair("network", "port"),
        pair("network", "ping"),
        pair("host", "service"),
    ]
    .into_iter()
    .collect();
    assert_eq!(availability, expected);

    for (plugin, metric) in [("web-vitals", "tls"), ("host", "disk_space")] {
        let found = declared
            .iter()
            .find(|(key, _)| *key == pair(plugin, metric))
            .unwrap_or_else(|| panic!("{plugin}/{metric} is not registered"));
        assert!(
            !found.1,
            "{plugin}/{metric} must not be an availability check"
        );
    }
}
