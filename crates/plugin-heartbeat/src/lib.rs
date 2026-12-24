//! BEACON heartbeat plugin: judges the check-ins a job sends to BEACON.
//!
//! Rationale: a backup or cron job cannot be reached, so BEACON cannot
//! probe it; the job reaches BEACON instead, by calling its secret
//! `/ping/<token>` URL each time it runs. Core owns that endpoint and only
//! records the check-ins. This plugin judges them, through the read-only
//! `CheckIns` seam, so the rule that turns "last ran 26 hours ago" into
//! Down is a plugin's, like every other monitoring rule, and alerts,
//! silences, incidents and reports treat a heartbeat as any other target.
//! Its one metric, `checkin`, applies only to `Address::Heartbeat`
//! targets, and web-vitals' and network's never do.

pub mod metrics;
pub mod ui;

use std::sync::Arc;

use beacon_core::checkins::CheckIns;
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};

/// Heartbeat checks: one metric, `checkin`.
///
/// Builds its metric once and hands the same instance out on every
/// [`Plugin::metrics`] call, as web-vitals and network do.
pub struct HeartbeatPlugin {
    metrics: Vec<Arc<dyn Metric>>,
}

impl HeartbeatPlugin {
    /// `checkins` is the store's seam in the running server, and
    /// `DetachedCheckIns` for callers that never probe.
    pub fn new(checkins: Arc<dyn CheckIns>) -> Self {
        Self {
            metrics: vec![Arc::new(metrics::checkin::CheckinMetric::new(checkins))],
        }
    }
}

/// By hand: `dyn Metric` is not `Debug`.
impl std::fmt::Debug for HeartbeatPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeartbeatPlugin").finish_non_exhaustive()
    }
}

impl Plugin for HeartbeatPlugin {
    fn id(&self) -> &str {
        "heartbeat"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        self.metrics.clone()
    }

    /// None: no analyst reads check-in samples.
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }

    fn ui(&self) -> UiManifest {
        ui::manifest::manifest()
    }
}

#[cfg(test)]
mod tests {
    use beacon_core::checkins::DetachedCheckIns;

    use super::*;

    #[test]
    fn the_plugin_is_heartbeat_with_checkin_and_no_analysts() {
        let plugin = HeartbeatPlugin::new(Arc::new(DetachedCheckIns));
        assert_eq!(plugin.id(), "heartbeat");
        let metrics = plugin.metrics();
        let ids: Vec<&str> = metrics.iter().map(|m| m.id()).collect();
        assert_eq!(ids, vec!["checkin"]);
        assert_eq!(
            metrics[0]
                .samples()
                .iter()
                .map(|s| s.name)
                .collect::<Vec<_>>(),
            ["since_checkin_seconds", "period_seconds"]
        );
        assert!(plugin.intelligence().is_empty());
        assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());
    }
}
