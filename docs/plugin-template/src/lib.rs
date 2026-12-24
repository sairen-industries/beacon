//! Copyable skeleton plugin.
//!
//! Rationale: `docs/plugin-template/` is a real, compiling, tested crate --
//! not documentation about a plugin, an actual one -- so it cannot silently
//! rot out of sync with `beacon_core::plugin`'s traits the way a markdown
//! code sample would. It is a workspace member (see the root `Cargo.toml`),
//! so CI builds it and runs its tests on every change, exactly like
//! `crates/plugin-web-vitals`. A template that does not compile is worse
//! than no template: it teaches the wrong shape with a straight face.
//!
//! To start a real plugin:
//!
//! 1. Copy this whole directory to `crates/plugin-<name>/`.
//! 2. Rename the package in `Cargo.toml` and add it to the workspace
//!    `members` list in the root `Cargo.toml` (and remove the
//!    `docs/plugin-template` entry there if you are not keeping the
//!    template itself around -- most repos should keep it).
//! 3. Work through `README.md`'s checklist.
//!
//! Read the full checklist and the seam rules in `README.md` before writing
//! any code -- several of them cost a review round the first time and are
//! not obvious from the trait signatures alone.

pub mod intelligence;
pub mod metrics;
pub mod ui;

use std::sync::Arc;

use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};

/// The template plugin: one example metric, one trivial analyst.
///
/// Rename this type and its `id()` when you copy this crate -- `"template"`
/// must become your plugin's real, stable id, matching `ui::manifest`'s
/// `plugin_id` and every metric's `config_for` lookup.
#[derive(Debug, Default)]
pub struct TemplatePlugin;

impl TemplatePlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Plugin for TemplatePlugin {
    fn id(&self) -> &str {
        "template"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(metrics::example::ExampleMetric::default())]
    }

    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(intelligence::baseline::BaselineAnalyst)]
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
    fn plugin_id_is_template() {
        assert_eq!(TemplatePlugin::new().id(), "template");
    }

    #[test]
    fn plugin_declares_the_example_metric() {
        let plugin = TemplatePlugin::new();
        let metrics = plugin.metrics();
        let ids: Vec<&str> = metrics.iter().map(|m| m.id()).collect();
        assert_eq!(ids, vec!["example"]);
    }

    #[test]
    fn plugin_declares_the_baseline_analyst() {
        let plugin = TemplatePlugin::new();
        let intelligence = plugin.intelligence();
        let ids: Vec<&str> = intelligence.iter().map(|a| a.id()).collect();
        assert_eq!(ids, vec!["baseline"]);
    }

    /// Startup-time validation: every analyst input must be emitted by some
    /// metric in the plugin, or `beacon_core::plugin::validate_inputs` fails
    /// loudly. This is the check that catches a renamed sample before it
    /// becomes a silently-dead analyst in production.
    #[test]
    fn analyst_inputs_are_satisfied_by_declared_metrics() {
        let plugin = TemplatePlugin::new();
        assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());
    }

    /// The target form shows this plugin's settings only for the address
    /// kinds in `UiManifest.target_kinds`, so that list must be exactly the
    /// kinds some metric's `Metric::applies_to` accepts: a missing kind
    /// hides the settings of a metric that still runs, and an extra one
    /// offers settings nothing reads. Add a target of every address kind
    /// here when a new one appears.
    #[test]
    fn target_kinds_are_the_kinds_some_metric_applies_to() {
        let plugin = TemplatePlugin::new();
        let url = beacon_core::testing::sample_target();
        let mut host = beacon_core::testing::sample_target();
        host.address = beacon_core::domain::Address::Host {
            host: beacon_core::config::parse_host("db.internal").unwrap(),
            port: Some(5432),
        };
        let mut heartbeat = beacon_core::testing::sample_target();
        heartbeat.address = beacon_core::domain::Address::Heartbeat {
            token: beacon_core::domain::HeartbeatToken::parse(&"a".repeat(22)).unwrap(),
        };
        let applied: Vec<String> = [url, host, heartbeat]
            .iter()
            .filter(|t| plugin.metrics().iter().any(|m| m.applies_to(t)))
            .map(|t| t.address.kind().to_string())
            .collect();
        assert_eq!(plugin.ui().target_kinds, applied);
    }
}
