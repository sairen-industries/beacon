//! BEACON network plugin: checks on host targets (a machine by name or
//! address, not a web page).
//!
//! Rationale: a database, a mail server or a router has no URL to fetch, so
//! the web-vitals metrics cannot watch it. This plugin's metrics apply only
//! to `Address::Host` targets, and web-vitals' only to URL targets, so a
//! target runs one plugin's checks or the other's, never both. `port` asks
//! whether a TCP port accepts a connection; `ping` whether the host answers
//! ICMP echo, over a socket that needs no privilege.

pub mod metrics;
pub mod ui;

use std::sync::Arc;

use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};

/// Network checks for host targets.
///
/// Builds its metrics once and hands the same instances out on every
/// [`Plugin::metrics`] call, as web-vitals does, so a metric that later
/// caches per target is reached by the supervisor's `Metric::forget`.
pub struct NetworkPlugin {
    metrics: Vec<Arc<dyn Metric>>,
}

impl NetworkPlugin {
    pub fn new() -> Self {
        Self {
            metrics: vec![
                Arc::new(metrics::port::PortMetric),
                Arc::new(metrics::ping::PingMetric::new()),
            ],
        }
    }
}

impl Default for NetworkPlugin {
    fn default() -> Self {
        Self::new()
    }
}

/// By hand: `dyn Metric` is not `Debug`.
impl std::fmt::Debug for NetworkPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkPlugin").finish_non_exhaustive()
    }
}

impl Plugin for NetworkPlugin {
    fn id(&self) -> &str {
        "network"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        self.metrics.clone()
    }

    /// None yet: no analyst reads network samples.
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }

    fn ui(&self) -> UiManifest {
        ui::manifest::manifest()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plugin_is_network_with_port_and_ping_and_no_analysts() {
        let plugin = NetworkPlugin::new();
        assert_eq!(plugin.id(), "network");
        let ids: Vec<String> = plugin.metrics().iter().map(|m| m.id().into()).collect();
        assert_eq!(ids, vec!["port", "ping"]);
        assert!(plugin.intelligence().is_empty());
        assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());
    }

    /// A heartbeat target is a job that calls BEACON, not a machine to
    /// reach: no network metric runs on it, whatever its settings say.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn no_network_metric_applies_to_a_heartbeat_target() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(NetworkPlugin::new())];
        let registry = beacon_core::plugin::build_registry(&plugins);
        let mut target = beacon_core::testing::sample_target();
        target.address = beacon_core::domain::Address::Heartbeat {
            token: beacon_core::domain::HeartbeatToken::parse(&"a".repeat(22)).unwrap(),
        };
        target.settings.insert(
            "network".to_string(),
            std::collections::BTreeMap::from([(
                "port".to_string(),
                toml::from_str("interval = \"30s\"").unwrap(),
            )]),
        );
        let applicable: Vec<String> = beacon_core::plugin::applicable(&registry, &target)
            .iter()
            .map(|(_, m)| m.id().to_string())
            .collect();
        assert!(applicable.is_empty(), "{applicable:?}");
    }
}
