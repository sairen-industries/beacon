//! The `UiManifest` this plugin hands the shell.
//!
//! Rationale: a free function returning a fresh value, as in web-vitals,
//! since `UiManifest` owns `String`s and `Vec`s that cannot be built at
//! compile time. Its `target_kinds` is `["host"]`: every metric here checks
//! a host target, so the target form hides these settings for a URL.

use beacon_core::plugin::{FieldKind, SettingsField, UiManifest};

/// This plugin's dashboard contribution: the settings of each metric,
/// tagged with the metric it configures, shown for host targets only.
pub fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "network".to_string(),
        nav_label: "Network".to_string(),
        settings_schema: vec![
            SettingsField {
                key: "interval".to_string(),
                label: "Port check interval".to_string(),
                kind: FieldKind::Duration,
                help: Some("How often to connect to the port, e.g. \"30s\".".to_string()),
                metric_id: "port".to_string(),
                default: Some("30s".to_string()),
            },
            SettingsField {
                key: "degraded_above".to_string(),
                label: "Slow connect above".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Connect time above which the port is Degraded, e.g. \"500ms\". \
                     Unset by default: connect time is measured but never judged slow."
                        .to_string(),
                ),
                metric_id: "port".to_string(),
                default: None,
            },
            SettingsField {
                key: "interval".to_string(),
                label: "Ping interval".to_string(),
                kind: FieldKind::Duration,
                help: Some("How often to ping the host, e.g. \"30s\".".to_string()),
                metric_id: "ping".to_string(),
                default: Some("30s".to_string()),
            },
            SettingsField {
                key: "count".to_string(),
                label: "Pings per check".to_string(),
                kind: FieldKind::Integer { min: 1, max: 20 },
                help: Some("Echo requests sent each check, 200 ms apart. Default 5.".to_string()),
                metric_id: "ping".to_string(),
                default: Some("5".to_string()),
            },
            SettingsField {
                key: "loss_degraded_pct".to_string(),
                label: "Degraded at loss (%)".to_string(),
                kind: FieldKind::Integer { min: 1, max: 100 },
                help: Some(
                    "Share of pings unanswered at or over which the host is Degraded. \
                     Default 40. No reply at all is Down."
                        .to_string(),
                ),
                metric_id: "ping".to_string(),
                default: Some("40".to_string()),
            },
            SettingsField {
                key: "degraded_above".to_string(),
                label: "Slow ping above".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Average round trip above which the host is Degraded, e.g. \"200ms\". \
                     Unset by default: round trips are measured but never judged slow."
                        .to_string(),
                ),
                metric_id: "ping".to_string(),
                default: None,
            },
        ],
        target_kinds: vec!["host".into()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_serves_host_targets_with_port_and_ping_fields() {
        let m = manifest();
        assert_eq!(m.plugin_id, "network");
        assert_eq!(m.target_kinds, vec!["host".to_string()]);
        let fields: Vec<(&str, &str)> = m
            .settings_schema
            .iter()
            .map(|f| (f.metric_id.as_str(), f.key.as_str()))
            .collect();
        assert_eq!(
            fields,
            vec![
                ("port", "interval"),
                ("port", "degraded_above"),
                ("ping", "interval"),
                ("ping", "count"),
                ("ping", "loss_degraded_pct"),
                ("ping", "degraded_above"),
            ]
        );
        // The form's bounds are `prepare`'s, so it cannot offer a value
        // the target would then fail to load with.
        let kind = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == "ping" && f.key == key)
                .map(|f| f.kind.clone())
        };
        assert_eq!(kind("count"), Some(FieldKind::Integer { min: 1, max: 20 }));
        assert_eq!(
            kind("loss_degraded_pct"),
            Some(FieldKind::Integer { min: 1, max: 100 })
        );
    }

    /// Each field's default is its metric's own `Config::default()`, as a
    /// person would type it. A slow limit is opt-in, so it has none. An
    /// unmatched field panics, so a new one can't skip its default.
    #[test]
    fn manifest_defaults_are_the_metric_defaults() {
        use std::time::Duration;

        use beacon_core::plugin::default_parses;
        use humantime_serde::re::humantime::format_duration;

        use crate::metrics::ping::PingConfig;
        use crate::metrics::port::PortConfig;

        let duration = |d: Duration| Some(format_duration(d).to_string());
        let opt_duration = |d: Option<Duration>| d.map(|d| format_duration(d).to_string());
        let (port, ping) = (PortConfig::default(), PingConfig::default());
        for field in manifest().settings_schema {
            let expected = match (field.metric_id.as_str(), field.key.as_str()) {
                ("port", "interval") => duration(port.interval),
                ("port", "degraded_above") => opt_duration(port.degraded_above),
                ("ping", "interval") => duration(ping.interval),
                ("ping", "count") => Some(ping.count.to_string()),
                ("ping", "loss_degraded_pct") => Some(ping.loss_degraded_pct.to_string()),
                ("ping", "degraded_above") => opt_duration(ping.degraded_above),
                (metric, key) => panic!("{metric}.{key} has no expected default"),
            };
            assert_eq!(field.default, expected, "{}.{}", field.metric_id, field.key);
            assert!(default_parses(&field), "{}.{}", field.metric_id, field.key);
        }
        let port_interval = manifest().settings_schema.remove(0).default;
        assert_eq!(port_interval.as_deref(), Some("30s"));
    }
}
