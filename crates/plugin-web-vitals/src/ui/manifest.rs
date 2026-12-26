//! The `UiManifest` this plugin hands the shell.
//!
//! Rationale: kept as a free function returning a fresh value rather than a
//! `const`, since `UiManifest` owns `String`s and `Vec`s that cannot be
//! built at compile time.

use beacon_core::plugin::{FieldKind, SettingsField, UiManifest};

use crate::metrics::headers::Check;

/// This plugin's dashboard contribution: settings fields for each metric's
/// thresholds, each tagged with the metric it configures, shown for URL
/// targets only since every metric here checks a URL. Its metrics are
/// drawn on the target page by the UI's metric views, not by panels.
pub fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "web-vitals".to_string(),
        nav_label: "Web Vitals".to_string(),
        settings_schema: vec![
            SettingsField {
                key: "warn_days".to_string(),
                label: "Warn at (days remaining)".to_string(),
                kind: FieldKind::Integer { min: 0, max: 365 },
                help: Some(
                    "Certificate is marked Degraded at or below this many days remaining."
                        .to_string(),
                ),
                metric_id: "tls".to_string(),
                default: Some("14".to_string()),
            },
            SettingsField {
                key: "critical_days".to_string(),
                label: "Critical at (days remaining)".to_string(),
                kind: FieldKind::Integer { min: 0, max: 365 },
                help: Some(
                    "Certificate is marked Down at or below this many days remaining.".to_string(),
                ),
                metric_id: "tls".to_string(),
                default: Some("3".to_string()),
            },
            SettingsField {
                key: "interval".to_string(),
                label: "Check interval".to_string(),
                kind: FieldKind::Duration,
                help: Some("How often to check the certificate, e.g. \"1h\".".to_string()),
                metric_id: "tls".to_string(),
                default: Some("1h".to_string()),
            },
            SettingsField {
                key: "follow_redirects".to_string(),
                label: "Follow redirects".to_string(),
                kind: FieldKind::Integer { min: 0, max: 10 },
                help: Some(
                    "Redirects to follow before judging the response. Default 0: a 3xx is \
                     judged as it stands, so it is Down unless the expected status names it."
                        .to_string(),
                ),
                metric_id: "uptime".to_string(),
                default: Some("0".to_string()),
            },
            SettingsField {
                key: "ttfb_budget".to_string(),
                label: "Time to first byte budget".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Time to first byte above which the site is Degraded, e.g. \"500ms\". \
                     Unset by default: performance is measured but never judged slow."
                        .to_string(),
                ),
                metric_id: "perf".to_string(),
                default: None,
            },
            SettingsField {
                key: "ttfb_down".to_string(),
                label: "Time to first byte limit".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Time to first byte above which the site is Down, e.g. \"5s\". \
                     Unset by default."
                        .to_string(),
                ),
                metric_id: "perf".to_string(),
                default: None,
            },
            SettingsField {
                key: "follow_redirects".to_string(),
                label: "Follow redirects".to_string(),
                kind: FieldKind::Integer { min: 0, max: 10 },
                help: Some(
                    "Redirects to follow before measuring the final response; security \
                     headers are read from the same response. Default 0."
                        .to_string(),
                ),
                metric_id: "perf".to_string(),
                default: Some("0".to_string()),
            },
            SettingsField {
                key: "required".to_string(),
                label: "Required checks".to_string(),
                kind: FieldKind::Text,
                help: Some(format!(
                    "Comma-separated checks that count towards the score; a failing one is \
                     Degraded. Defaults to all six on HTTPS ({}), and none (advisory-only) \
                     on plain HTTP unless set.",
                    Check::ALL
                        .map(|c| format!("{} ({})", c.name(), c.label()))
                        .join(", ")
                )),
                metric_id: "headers".to_string(),
                default: None,
            },
            SettingsField {
                key: "down_below".to_string(),
                label: "Down below score".to_string(),
                kind: FieldKind::Integer { min: 0, max: 100 },
                help: Some(
                    "A score (0-100) below which the site is Down. Unset by default: a \
                     missing header is Degraded, never Down."
                        .to_string(),
                ),
                metric_id: "headers".to_string(),
                default: None,
            },
            SettingsField {
                key: "expected_addresses".to_string(),
                label: "Expected addresses".to_string(),
                kind: FieldKind::Text,
                help: Some(
                    "Comma-separated IP addresses the name may resolve to; any other address \
                     is Down. Empty by default: any answer is accepted."
                        .to_string(),
                ),
                metric_id: "dns".to_string(),
                default: None,
            },
            SettingsField {
                key: "degraded_above".to_string(),
                label: "Degraded above".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "Resolve time above which the site is Degraded, e.g. \"200ms\". \
                     Unset by default."
                        .to_string(),
                ),
                metric_id: "dns".to_string(),
                default: None,
            },
            SettingsField {
                key: "expect".to_string(),
                label: "Expected phrases".to_string(),
                kind: FieldKind::Text,
                help: Some(
                    "Phrases the page must contain, comma-separated. Matched \
                     case-insensitively in the HTML the server sends."
                        .to_string(),
                ),
                metric_id: "content".to_string(),
                default: None,
            },
            SettingsField {
                key: "forbid".to_string(),
                label: "Forbidden phrases".to_string(),
                kind: FieldKind::Text,
                help: Some(
                    "Phrases the page must not contain, comma-separated, e.g. \
                     \"Fatal error\". Matched case-insensitively in the HTML the server sends."
                        .to_string(),
                ),
                metric_id: "content".to_string(),
                default: None,
            },
            SettingsField {
                key: "interval".to_string(),
                label: "Check interval".to_string(),
                kind: FieldKind::Duration,
                help: Some(
                    "How often to check the page's content, e.g. \"1m\". It reads \
                     performance's latest fetch, so a shorter interval than performance's \
                     fetches the page again."
                        .to_string(),
                ),
                metric_id: "content".to_string(),
                default: Some("1m".to_string()),
            },
            SettingsField {
                key: "warn_days".to_string(),
                label: "Warn at (days remaining)".to_string(),
                kind: FieldKind::Integer { min: 0, max: 365 },
                help: Some(
                    "Domain registration is marked Degraded at or below this many days \
                     remaining."
                        .to_string(),
                ),
                metric_id: "domain_expiry".to_string(),
                default: Some("30".to_string()),
            },
            SettingsField {
                key: "critical_days".to_string(),
                label: "Critical at (days remaining)".to_string(),
                kind: FieldKind::Integer { min: 0, max: 365 },
                help: Some(
                    "Domain registration is marked Down at or below this many days \
                     remaining."
                        .to_string(),
                ),
                metric_id: "domain_expiry".to_string(),
                default: Some("7".to_string()),
            },
            SettingsField {
                key: "interval".to_string(),
                label: "Check interval".to_string(),
                kind: FieldKind::Duration,
                help: Some("How often to check the domain registration, e.g. \"24h\".".to_string()),
                metric_id: "domain_expiry".to_string(),
                default: Some("1day".to_string()),
            },
            SettingsField {
                key: "domain".to_string(),
                label: "Registered domain".to_string(),
                kind: FieldKind::Text,
                help: Some(
                    "The registered domain, e.g. example.co.uk, when BEACON cannot find it \
                     from the host name."
                        .to_string(),
                ),
                metric_id: "domain_expiry".to_string(),
                default: None,
            },
        ],
        target_kinds: vec!["url".into()],
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Every web-vitals metric checks a URL, so the target form shows these
    /// settings for URL targets only.
    #[test]
    fn manifest_serves_url_targets_only() {
        assert_eq!(manifest().target_kinds, vec!["url".to_string()]);
    }

    #[test]
    fn manifest_declares_tls_threshold_settings() {
        let m = manifest();
        let keys: Vec<&str> = m.settings_schema.iter().map(|f| f.key.as_str()).collect();
        assert!(keys.contains(&"warn_days"));
        assert!(keys.contains(&"critical_days"));
        assert!(keys.contains(&"interval"));
    }

    #[test]
    fn every_new_setting_is_declared_for_its_metric() {
        let fields: Vec<(String, String)> = manifest()
            .settings_schema
            .iter()
            .map(|f| (f.metric_id.clone(), f.key.clone()))
            .collect();
        for (metric, key) in [
            ("perf", "ttfb_budget"),
            ("perf", "ttfb_down"),
            ("perf", "follow_redirects"),
            ("uptime", "follow_redirects"),
            ("headers", "required"),
            ("headers", "down_below"),
            ("dns", "expected_addresses"),
            ("dns", "degraded_above"),
        ] {
            assert!(
                fields.contains(&(metric.into(), key.into())),
                "missing {metric}.{key}"
            );
        }
    }

    /// The `required` setting takes short names, so its help pairs each
    /// with the header it checks.
    #[test]
    fn required_help_names_each_check_with_its_header() {
        let help = manifest()
            .settings_schema
            .into_iter()
            .find(|f| f.metric_id == "headers" && f.key == "required")
            .and_then(|f| f.help)
            .unwrap();
        for pair in [
            "hsts (Strict-Transport-Security)",
            "csp (Content-Security-Policy)",
            "nosniff (X-Content-Type-Options)",
            "referrer_policy (Referrer-Policy)",
            "frame_options (X-Frame-Options)",
            "secure_cookies (Secure cookies)",
        ] {
            assert!(help.contains(pair), "{pair} missing from: {help}");
        }
    }

    #[test]
    fn manifest_declares_content_and_domain_expiry_settings() {
        let m = manifest();
        let kind = |metric: &str, key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == metric && f.key == key)
                .map(|f| f.kind.clone())
        };
        for (metric, key, expected) in [
            ("content", "expect", FieldKind::Text),
            ("content", "forbid", FieldKind::Text),
            ("content", "interval", FieldKind::Duration),
            (
                "domain_expiry",
                "warn_days",
                FieldKind::Integer { min: 0, max: 365 },
            ),
            (
                "domain_expiry",
                "critical_days",
                FieldKind::Integer { min: 0, max: 365 },
            ),
            ("domain_expiry", "interval", FieldKind::Duration),
            ("domain_expiry", "domain", FieldKind::Text),
        ] {
            assert_eq!(kind(metric, key), Some(expected), "{metric}.{key}");
        }
    }

    /// Each field's default is its metric's own `Config::default()`, as a
    /// person would type it: the form shows it as a blank field's value.
    /// An opt-in (no budget, no expected set, no phrase, no domain) has
    /// none. An unmatched field panics, so a new one can't skip its default.
    #[test]
    fn manifest_defaults_are_the_metric_defaults() {
        use std::time::Duration;

        use beacon_core::plugin::default_parses;
        use humantime_serde::re::humantime::format_duration;

        use crate::metrics::content::{phrases, ContentConfig};
        use crate::metrics::dns::DnsConfig;
        use crate::metrics::domain_expiry::DomainExpiryConfig;
        use crate::metrics::headers::HeadersConfig;
        use crate::metrics::perf::PerfConfig;
        use crate::metrics::tls::TlsConfig;
        use crate::metrics::uptime::UptimeConfig;

        let duration = |d: Duration| Some(format_duration(d).to_string());
        let opt_duration = |d: Option<Duration>| d.map(|d| format_duration(d).to_string());
        let list = |l: &str| Some(phrases(l).join(", ")).filter(|s| !s.is_empty());
        let (tls, uptime, perf) = (
            TlsConfig::default(),
            UptimeConfig::default(),
            PerfConfig::default(),
        );
        let (headers, dns, content, domain) = (
            HeadersConfig::default(),
            DnsConfig::default(),
            ContentConfig::default(),
            DomainExpiryConfig::default(),
        );
        for field in manifest().settings_schema {
            let expected = match (field.metric_id.as_str(), field.key.as_str()) {
                ("tls", "warn_days") => Some(tls.warn_days.to_string()),
                ("tls", "critical_days") => Some(tls.critical_days.to_string()),
                ("tls", "interval") => duration(tls.interval),
                ("uptime", "follow_redirects") => Some(uptime.follow_redirects.to_string()),
                ("perf", "ttfb_budget") => opt_duration(perf.ttfb_budget),
                ("perf", "ttfb_down") => opt_duration(perf.ttfb_down),
                ("perf", "follow_redirects") => Some(perf.follow_redirects.to_string()),
                ("headers", "required") => headers
                    .required
                    .as_deref()
                    .map(|r| phrases(r).join(", "))
                    .filter(|s| !s.is_empty()),
                ("headers", "down_below") => headers.down_below.map(|n| n.to_string()),
                ("dns", "expected_addresses") => list(&dns.expected_addresses),
                ("dns", "degraded_above") => opt_duration(dns.degraded_above),
                ("content", "expect") => list(&content.expect),
                ("content", "forbid") => list(&content.forbid),
                ("content", "interval") => duration(content.interval),
                ("domain_expiry", "warn_days") => Some(domain.warn_days.to_string()),
                ("domain_expiry", "critical_days") => Some(domain.critical_days.to_string()),
                ("domain_expiry", "interval") => duration(domain.interval),
                ("domain_expiry", "domain") => domain.domain.clone(),
                (metric, key) => panic!("{metric}.{key} has no expected default"),
            };
            assert_eq!(field.default, expected, "{}.{}", field.metric_id, field.key);
            assert!(default_parses(&field), "{}.{}", field.metric_id, field.key);
        }
        // Pinned as humantime prints them, so a change of format shows here.
        let default = |metric: &str, key: &str| {
            manifest()
                .settings_schema
                .into_iter()
                .find(|f| f.metric_id == metric && f.key == key)
                .and_then(|f| f.default)
        };
        assert_eq!(default("tls", "interval").as_deref(), Some("1h"));
        assert_eq!(default("content", "interval").as_deref(), Some("1m"));
        assert_eq!(
            default("domain_expiry", "interval").as_deref(),
            Some("1day")
        );
        assert_eq!(default("headers", "required"), None);
    }
}
