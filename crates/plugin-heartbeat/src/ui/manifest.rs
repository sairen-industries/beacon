//! The `UiManifest` this plugin hands the shell.
//!
//! Rationale: a free function returning a fresh value, as in web-vitals
//! and network, since `UiManifest` owns `String`s and `Vec`s that cannot be
//! built at compile time. Its `target_kinds` is `["heartbeat"]`: `checkin`
//! judges only heartbeat targets, so the target form shows these settings
//! for that kind alone. `period` comes first because it is the one a job
//! most needs set; `grace` and `interval` have defaults that usually fit.

use beacon_core::plugin::{FieldKind, SettingsField, UiManifest};

/// One of `checkin`'s duration fields, with its default as a person would
/// type it.
fn field(key: &str, default: &str, label: &str, help: &str) -> SettingsField {
    SettingsField {
        key: key.to_string(),
        label: label.to_string(),
        kind: FieldKind::Duration,
        help: Some(help.to_string()),
        metric_id: "checkin".to_string(),
        default: Some(default.to_string()),
    }
}

/// This plugin's dashboard contribution: the `checkin` metric's settings,
/// shown for heartbeat targets only.
pub fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "heartbeat".to_string(),
        nav_label: "Heartbeat".to_string(),
        settings_schema: vec![
            field(
                "period",
                "1day",
                "Expected every",
                "How often the job runs, e.g. \"1d\" or \"15m\".",
            ),
            field(
                "grace",
                "1h",
                "Grace",
                "How late a check-in may be before the heartbeat is Down. Default 1h.",
            ),
            field(
                "interval",
                "30s",
                "Check interval",
                "How often BEACON looks for a missed check-in. Default 30s.",
            ),
        ],
        target_kinds: vec!["heartbeat".into()],
    }
}

#[cfg(test)]
mod tests {
    use beacon_core::plugin::FieldKind;

    use super::*;

    #[test]
    fn target_kinds_are_heartbeat() {
        let m = manifest();
        assert_eq!(m.plugin_id, "heartbeat");
        assert_eq!(m.nav_label, "Heartbeat");
        assert_eq!(m.target_kinds, vec!["heartbeat".to_string()]);
        let fields: Vec<(&str, &str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .map(|f| {
                (
                    f.metric_id.as_str(),
                    f.key.as_str(),
                    f.label.as_str(),
                    f.kind.clone(),
                )
            })
            .collect();
        assert_eq!(
            fields,
            vec![
                ("checkin", "period", "Expected every", FieldKind::Duration),
                ("checkin", "grace", "Grace", FieldKind::Duration),
                ("checkin", "interval", "Check interval", FieldKind::Duration),
            ]
        );
        let help = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.key == key)
                .and_then(|f| f.help.clone())
        };
        assert_eq!(
            help("period").as_deref(),
            Some("How often the job runs, e.g. \"1d\" or \"15m\".")
        );
        assert_eq!(
            help("grace").as_deref(),
            Some("How late a check-in may be before the heartbeat is Down. Default 1h.")
        );
        assert_eq!(
            help("interval").as_deref(),
            Some("How often BEACON looks for a missed check-in. Default 30s.")
        );
    }

    /// Each field's default is `checkin`'s own `CheckinConfig::default()`,
    /// as a person would type it. An unmatched field panics, so a new one
    /// can't skip its default.
    #[test]
    fn manifest_defaults_are_the_metric_defaults() {
        use beacon_core::plugin::default_parses;
        use humantime::format_duration;

        use crate::metrics::checkin::CheckinConfig;

        let checkin = CheckinConfig::default();
        for field in manifest().settings_schema {
            let expected = match (field.metric_id.as_str(), field.key.as_str()) {
                ("checkin", "period") => format_duration(checkin.period).to_string(),
                ("checkin", "grace") => format_duration(checkin.grace).to_string(),
                ("checkin", "interval") => format_duration(checkin.interval).to_string(),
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
        // Pinned as humantime prints them, so a change of format shows here.
        let defaults: Vec<Option<String>> = manifest()
            .settings_schema
            .into_iter()
            .map(|f| f.default)
            .collect();
        assert_eq!(
            defaults,
            vec![Some("1day".into()), Some("1h".into()), Some("30s".into())]
        );
    }
}
