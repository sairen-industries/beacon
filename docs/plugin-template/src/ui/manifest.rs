//! The `UiManifest` this plugin hands the shell.
//!
//! Rationale: kept as a free function returning a fresh value rather than a
//! `const`, since `UiManifest` owns `String`s and `Vec`s that cannot be
//! built at compile time -- same reason as
//! `crates/plugin-web-vitals/src/ui/manifest.rs`, whose shape this copies.
//!
//! The manifest carries the nav label and the settings form only. Each
//! metric is drawn on the target page by its metric view, registered in
//! `ui/src/panels/registry.ts` (see `ui/view-example.ts`).

use beacon_core::plugin::{FieldKind, SettingsField, UiManifest};

/// This plugin's dashboard contribution: settings fields for the example
/// metric's thresholds.
///
/// Rename `"template"` to your plugin's real id when you copy this file --
/// it must match `Plugin::id()` in `src/lib.rs`.
pub fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "template".to_string(),
        nav_label: "Template".to_string(),
        settings_schema: vec![
            SettingsField {
                key: "port".to_string(),
                label: "Port".to_string(),
                kind: FieldKind::Integer {
                    min: 1,
                    max: 65_535,
                },
                help: Some("TCP port to probe.".to_string()),
                metric_id: "example".to_string(),
                default: Some("443".to_string()),
            },
            SettingsField {
                key: "degraded_above".to_string(),
                label: "Degraded above".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Connect latency above which the probe counts as Degraded, e.g. \"1s\"."
                        .to_string(),
                ),
                metric_id: "example".to_string(),
                default: Some("1s".to_string()),
            },
            SettingsField {
                key: "interval".to_string(),
                label: "Probe interval".to_string(),
                kind: FieldKind::Duration,
                help: Some("How often to probe, e.g. \"30s\".".to_string()),
                metric_id: "example".to_string(),
                default: Some("30s".to_string()),
            },
        ],
        // The address kinds (`Address::kind`: "url", "host" or
        // "heartbeat") your metrics apply to. List every kind any of your
        // metrics accepts in `Metric::applies_to`, and no other; the target
        // form hides your settings for the others.
        // `ExampleMetric::applies_to` accepts URLs and hosts, not heartbeats.
        target_kinds: vec!["url".into(), "host".into()],
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn manifest_declares_example_settings_fields() {
        let m = manifest();
        let keys: Vec<&str> = m.settings_schema.iter().map(|f| f.key.as_str()).collect();
        assert!(keys.contains(&"port"));
        assert!(keys.contains(&"degraded_above"));
        assert!(keys.contains(&"interval"));
    }

    /// Each field's default is the metric's own `ExampleConfig::default()`,
    /// as a person would type it: the form shows it as a blank field's
    /// value. Give a setting that is opt-in `None`. An unmatched field
    /// panics, so a new one can't skip its default.
    #[test]
    fn manifest_defaults_are_the_metric_defaults() {
        use beacon_core::plugin::default_parses;
        use humantime_serde::re::humantime::format_duration;

        use crate::metrics::example::ExampleConfig;

        let example = ExampleConfig::default();
        for field in manifest().settings_schema {
            let expected = match (field.metric_id.as_str(), field.key.as_str()) {
                ("example", "port") => example.port.to_string(),
                ("example", "degraded_above") => {
                    format_duration(example.degraded_above).to_string()
                }
                ("example", "interval") => format_duration(example.interval).to_string(),
                (metric, key) => panic!("{metric}.{key} has no expected default"),
            };
            assert_eq!(
                field.default.as_deref(),
                Some(expected.as_str()),
                "{}.{}",
                field.metric_id,
                field.key
            );
            assert!(default_parses(&field), "{}.{}", field.metric_id, field.key);
        }
    }
}
