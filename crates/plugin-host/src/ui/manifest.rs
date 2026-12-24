//! The `UiManifest` this plugin hands the shell.
//!
//! Rationale: a free function returning a fresh value, as in the other
//! plugins, since `UiManifest` owns `String`s and `Vec`s that cannot be
//! built at compile time. Its `target_kinds` is `["host"]`: every host
//! metric judges only host targets, so the target form shows these
//! settings for that kind alone. It lists every metric's fields, each
//! metric's interval among them. The exporter's URL comes first: setting it is what turns the host
//! checks on, and every other field is read only once it is set.

use beacon_core::plugin::{FieldKind, SettingsField, UiManifest};

/// One of `metric`'s fields. `default` is the metric's own default as a
/// person would type it, or None for an opt-in.
fn field(
    metric: &str,
    key: &str,
    default: Option<&str>,
    label: &str,
    kind: FieldKind,
    help: &str,
) -> SettingsField {
    SettingsField {
        key: key.to_string(),
        label: label.to_string(),
        kind,
        help: Some(help.to_string()),
        metric_id: metric.to_string(),
        default: default.map(str::to_string),
    }
}

/// `exporter`'s fields: the opt-in URL, its cadence and its slow limit.
fn exporter_fields() -> Vec<SettingsField> {
    vec![
        field(
            "exporter",
            "url",
            None,
            "Exporter URL",
            FieldKind::Text,
            "e.g. http://db.internal:9100/metrics (node_exporter) or :9182/metrics \
             (windows_exporter). Setting it turns on the host checks.",
        ),
        field(
            "exporter",
            "interval",
            Some("30s"),
            "Scrape interval",
            FieldKind::Duration,
            "How often the exporter check scrapes and reports. The other checks keep \
             their own intervals and scrape again when the latest scrape is older than \
             half of theirs, so raising this alone does not scrape less. Default 30s.",
        ),
        field(
            "exporter",
            "degraded_above",
            None,
            "Slow scrape",
            FieldKind::Duration,
            "Degraded when a scrape takes longer than this, e.g. \"2s\". Unset by default.",
        ),
    ]
}

/// `cpu`'s fields: its cadence and its two busy thresholds.
fn cpu_fields() -> Vec<SettingsField> {
    let pct = || FieldKind::Integer { min: 1, max: 100 };
    vec![
        field(
            "cpu",
            "interval",
            Some("30s"),
            "CPU check interval",
            FieldKind::Duration,
            "How often BEACON reads CPU busy time. Default 30s.",
        ),
        field(
            "cpu",
            "degraded_above",
            Some("90"),
            "Degraded at CPU %",
            pct(),
            "Degraded when the CPUs are at least this busy between two scrapes. Default 90.",
        ),
        field(
            "cpu",
            "down_above",
            None,
            "Down at CPU %",
            pct(),
            "Down when the CPUs are at least this busy. Unset by default: a busy CPU \
             alone is not an outage.",
        ),
    ]
}

/// `memory`'s fields: its cadence and its two used thresholds.
fn memory_fields() -> Vec<SettingsField> {
    let pct = || FieldKind::Integer { min: 1, max: 100 };
    vec![
        field(
            "memory",
            "interval",
            Some("30s"),
            "Memory check interval",
            FieldKind::Duration,
            "How often BEACON reads memory in use. Default 30s.",
        ),
        field(
            "memory",
            "degraded_above",
            Some("90"),
            "Degraded at memory %",
            pct(),
            "Degraded when at least this much memory is in use, counting caches the \
             system can hand back as free. Default 90.",
        ),
        field(
            "memory",
            "down_above",
            None,
            "Down at memory %",
            pct(),
            "Down when at least this much memory is in use. Unset by default.",
        ),
    ]
}

/// `disk_space`'s fields: its cadence, two full thresholds, the forecast's
/// warning and the mounts to check.
fn disk_space_fields() -> Vec<SettingsField> {
    let pct = || FieldKind::Integer { min: 1, max: 100 };
    vec![
        field(
            "disk_space",
            "interval",
            Some("30s"),
            "Disk space check interval",
            FieldKind::Duration,
            "How often BEACON reads disk space. Default 30s.",
        ),
        field(
            "disk_space",
            "degraded_above",
            Some("85"),
            "Degraded at % full",
            pct(),
            "Degraded when any checked disk is at least this full. Default 85.",
        ),
        field(
            "disk_space",
            "down_above",
            Some("95"),
            "Down at % full",
            pct(),
            "Down when any checked disk is at least this full. Default 95.",
        ),
        field(
            "disk_space",
            "fill_warning",
            Some("1day"),
            "Fill warning",
            FieldKind::Duration,
            "Degraded when a disk is forecast to fill within this. Default 24h; 0s turns \
             the forecast off.",
        ),
        field(
            "disk_space",
            "mounts",
            None,
            "Mounts to check",
            FieldKind::Text,
            "Comma-separated mount points or volumes, e.g. /, /var or C:, D:. Empty \
             checks every disk.",
        ),
    ]
}

/// `disk_io`'s fields: its cadence and its two busy thresholds.
fn disk_io_fields() -> Vec<SettingsField> {
    let pct = || FieldKind::Integer { min: 1, max: 100 };
    vec![
        field(
            "disk_io",
            "interval",
            Some("30s"),
            "Disk activity check interval",
            FieldKind::Duration,
            "How often BEACON reads disk busy time. Default 30s.",
        ),
        field(
            "disk_io",
            "degraded_above",
            Some("90"),
            "Degraded at disk busy %",
            pct(),
            "Degraded when the busiest disk was busy at least this share of the time \
             between two scrapes. Default 90.",
        ),
        field(
            "disk_io",
            "down_above",
            None,
            "Down at disk busy %",
            pct(),
            "Down when the busiest disk was at least this busy. Unset by default: a busy \
             disk alone is not an outage.",
        ),
    ]
}

/// `service`'s fields: the names to check, the opt-in, and its cadence.
fn service_fields() -> Vec<SettingsField> {
    vec![
        field(
            "service",
            "names",
            None,
            "Services",
            FieldKind::Text,
            "Comma-separated names, e.g. postgresql, nginx. Linux needs node_exporter's \
             --collector.systemd; Windows uses windows_exporter's service collector.",
        ),
        field(
            "service",
            "interval",
            Some("30s"),
            "Service check interval",
            FieldKind::Duration,
            "How often BEACON reads the services' states. Default 30s.",
        ),
    ]
}

/// `traffic`'s fields: its own opt-in URL, the counter and label to read,
/// its two 5xx thresholds, the minimum to judge, and its cadence.
fn traffic_fields() -> Vec<SettingsField> {
    let pct = || FieldKind::Integer { min: 1, max: 100 };
    vec![
        field(
            "traffic",
            "url",
            None,
            "Metrics URL",
            FieldKind::Text,
            "The app's or nginx exporter's /metrics URL; setting it turns traffic on. \
             May be the exporter URL.",
        ),
        field(
            "traffic",
            "counter",
            Some("http_requests_total"),
            "Request counter",
            FieldKind::Text,
            "The counter of requests served. Default http_requests_total; \
             OpenTelemetry apps use http_server_request_duration_seconds_count.",
        ),
        field(
            "traffic",
            "status_label",
            Some("code"),
            "Status label",
            FieldKind::Text,
            "The counter's label holding the HTTP status. Default code; \
             OpenTelemetry apps use http_response_status_code.",
        ),
        field(
            "traffic",
            "error_degraded_pct",
            Some("5"),
            "Degraded at 5xx %",
            pct(),
            "Degraded when at least this share of requests failed with 5xx between \
             two scrapes. Default 5.",
        ),
        field(
            "traffic",
            "error_down_pct",
            Some("50"),
            "Down at 5xx %",
            pct(),
            "Down when at least this share of requests failed with 5xx. Default 50.",
        ),
        field(
            "traffic",
            "min_requests",
            Some("20"),
            "Minimum requests",
            FieldKind::Integer {
                min: 1,
                max: 100_000,
            },
            "With fewer requests than this between two scrapes, only the rate is \
             reported, with no error verdict. Default 20.",
        ),
        field(
            "traffic",
            "interval",
            Some("30s"),
            "Traffic check interval",
            FieldKind::Duration,
            "How often BEACON scrapes the metrics URL. Default 30s.",
        ),
    ]
}

/// This plugin's dashboard contribution, shown for host targets only.
pub fn manifest() -> UiManifest {
    UiManifest {
        plugin_id: "host".to_string(),
        nav_label: "Host".to_string(),
        settings_schema: exporter_fields()
            .into_iter()
            .chain(cpu_fields())
            .chain(memory_fields())
            .chain(disk_space_fields())
            .chain(disk_io_fields())
            .chain(service_fields())
            .chain(traffic_fields())
            .collect(),
        target_kinds: vec!["host".into()],
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use beacon_core::plugin::FieldKind;

    use super::*;

    #[test]
    fn the_exporter_fields_come_first_with_the_opt_in_url() {
        let m = manifest();
        assert_eq!(m.plugin_id, "host");
        assert_eq!(m.target_kinds, vec!["host".to_string()]);
        let exporter: Vec<(&str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "exporter")
            .map(|f| (f.key.as_str(), f.kind.clone()))
            .collect();
        assert_eq!(
            exporter,
            vec![
                ("url", FieldKind::Text),
                ("interval", FieldKind::Duration),
                ("degraded_above", FieldKind::Duration),
            ]
        );
        let url = &m.settings_schema[0];
        assert_eq!(
            (url.metric_id.as_str(), url.key.as_str()),
            ("exporter", "url")
        );
        assert_eq!(url.label, "Exporter URL");
        assert_eq!(
            url.help.as_deref(),
            Some(
                "e.g. http://db.internal:9100/metrics (node_exporter) or :9182/metrics \
                 (windows_exporter). Setting it turns on the host checks."
            )
        );
    }

    #[test]
    fn the_cpu_fields_are_its_interval_and_two_percent_thresholds() {
        let m = manifest();
        let cpu: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "cpu")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        let pct = FieldKind::Integer { min: 1, max: 100 };
        assert_eq!(
            cpu,
            vec![
                ("interval", "CPU check interval", FieldKind::Duration),
                ("degraded_above", "Degraded at CPU %", pct.clone()),
                ("down_above", "Down at CPU %", pct),
            ]
        );
        let exporter_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "exporter")
            .unwrap();
        let cpu_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "cpu")
            .unwrap();
        assert!(
            exporter_last < cpu_first,
            "the exporter's fields come first"
        );
        for f in m.settings_schema.iter().filter(|f| f.metric_id == "cpu") {
            assert!(
                f.help.as_deref().is_some_and(|h| !h.is_empty()),
                "{}",
                f.key
            );
        }
    }

    #[test]
    fn the_memory_fields_follow_cpu_with_two_percent_thresholds() {
        let m = manifest();
        let memory: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "memory")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        let pct = FieldKind::Integer { min: 1, max: 100 };
        assert_eq!(
            memory,
            vec![
                ("interval", "Memory check interval", FieldKind::Duration),
                ("degraded_above", "Degraded at memory %", pct.clone()),
                ("down_above", "Down at memory %", pct),
            ]
        );
        let cpu_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "cpu")
            .unwrap();
        let memory_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "memory")
            .unwrap();
        assert!(cpu_last < memory_first, "memory's fields follow cpu's");
        for f in m.settings_schema.iter().filter(|f| f.metric_id == "memory") {
            assert!(
                f.help.as_deref().is_some_and(|h| !h.is_empty()),
                "{}",
                f.key
            );
        }
    }

    #[test]
    fn the_disk_space_fields_follow_memory() {
        let m = manifest();
        let disk: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "disk_space")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        let pct = FieldKind::Integer { min: 1, max: 100 };
        assert_eq!(
            disk,
            vec![
                ("interval", "Disk space check interval", FieldKind::Duration),
                ("degraded_above", "Degraded at % full", pct.clone()),
                ("down_above", "Down at % full", pct),
                ("fill_warning", "Fill warning", FieldKind::Duration),
                ("mounts", "Mounts to check", FieldKind::Text),
            ]
        );
        let help = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == "disk_space" && f.key == key)
                .and_then(|f| f.help.clone())
                .unwrap()
        };
        assert_eq!(
            help("fill_warning"),
            "Degraded when a disk is forecast to fill within this. Default 24h; 0s turns \
             the forecast off."
        );
        assert_eq!(
            help("mounts"),
            "Comma-separated mount points or volumes, e.g. /, /var or C:, D:. Empty \
             checks every disk."
        );
        for key in ["interval", "degraded_above", "down_above"] {
            assert!(!help(key).is_empty(), "{key}");
        }
        assert!(help("degraded_above").contains("85"));
        assert!(help("down_above").contains("95"));
        let memory_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "memory")
            .unwrap();
        let disk_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "disk_space")
            .unwrap();
        assert!(
            memory_last < disk_first,
            "disk_space's fields follow memory's"
        );
    }

    #[test]
    fn the_disk_io_fields_follow_disk_space_with_two_percent_thresholds() {
        let m = manifest();
        let disk_io: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "disk_io")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        let pct = FieldKind::Integer { min: 1, max: 100 };
        assert_eq!(
            disk_io,
            vec![
                (
                    "interval",
                    "Disk activity check interval",
                    FieldKind::Duration
                ),
                ("degraded_above", "Degraded at disk busy %", pct.clone()),
                ("down_above", "Down at disk busy %", pct),
            ]
        );
        let disk_space_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "disk_space")
            .unwrap();
        let disk_io_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "disk_io")
            .unwrap();
        assert!(
            disk_space_last < disk_io_first,
            "disk_io's fields follow disk_space's"
        );
        let help = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == "disk_io" && f.key == key)
                .and_then(|f| f.help.clone())
                .unwrap()
        };
        for key in ["interval", "degraded_above", "down_above"] {
            assert!(!help(key).is_empty(), "{key}");
        }
        assert!(help("interval").contains("30s"));
        assert!(help("degraded_above").contains("90"));
        assert!(help("down_above").contains("Unset by default"));
    }

    #[test]
    fn the_service_fields_follow_disk_io_with_names_and_interval() {
        let m = manifest();
        let service: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "service")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        assert_eq!(
            service,
            vec![
                ("names", "Services", FieldKind::Text),
                ("interval", "Service check interval", FieldKind::Duration),
            ]
        );
        let help = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == "service" && f.key == key)
                .and_then(|f| f.help.clone())
                .unwrap()
        };
        assert_eq!(
            help("names"),
            "Comma-separated names, e.g. postgresql, nginx. Linux needs node_exporter's \
             --collector.systemd; Windows uses windows_exporter's service collector."
        );
        assert!(help("interval").contains("30s"));
        let disk_io_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "disk_io")
            .unwrap();
        let service_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "service")
            .unwrap();
        assert!(
            disk_io_last < service_first,
            "service's fields follow disk_io's"
        );
    }

    #[test]
    fn the_traffic_fields_follow_service_with_the_opt_in_url_first() {
        let m = manifest();
        let traffic: Vec<(&str, &str, FieldKind)> = m
            .settings_schema
            .iter()
            .filter(|f| f.metric_id == "traffic")
            .map(|f| (f.key.as_str(), f.label.as_str(), f.kind.clone()))
            .collect();
        let pct = FieldKind::Integer { min: 1, max: 100 };
        assert_eq!(
            traffic,
            vec![
                ("url", "Metrics URL", FieldKind::Text),
                ("counter", "Request counter", FieldKind::Text),
                ("status_label", "Status label", FieldKind::Text),
                ("error_degraded_pct", "Degraded at 5xx %", pct.clone()),
                ("error_down_pct", "Down at 5xx %", pct),
                (
                    "min_requests",
                    "Minimum requests",
                    FieldKind::Integer {
                        min: 1,
                        max: 100_000
                    }
                ),
                ("interval", "Traffic check interval", FieldKind::Duration),
            ]
        );
        let help = |key: &str| {
            m.settings_schema
                .iter()
                .find(|f| f.metric_id == "traffic" && f.key == key)
                .and_then(|f| f.help.clone())
                .unwrap()
        };
        assert_eq!(
            help("url"),
            "The app's or nginx exporter's /metrics URL; setting it turns traffic on. \
             May be the exporter URL."
        );
        assert!(help("counter").contains("http_requests_total"));
        assert!(help("counter").contains("http_server_request_duration_seconds_count"));
        assert!(help("status_label").contains("code"));
        assert!(help("status_label").contains("http_response_status_code"));
        assert!(help("error_degraded_pct").contains("Default 5."));
        assert!(help("error_down_pct").contains("Default 50."));
        assert!(help("min_requests").contains("Default 20."));
        assert!(help("interval").contains("30s"));
        let service_last = m
            .settings_schema
            .iter()
            .rposition(|f| f.metric_id == "service")
            .unwrap();
        let traffic_first = m
            .settings_schema
            .iter()
            .position(|f| f.metric_id == "traffic")
            .unwrap();
        assert!(
            service_last < traffic_first,
            "traffic's fields follow service's"
        );
    }

    /// Each field's default is its metric's own `Config::default()`, as a
    /// person would type it. The exporter and service leave `interval`
    /// unset in their config and read it as their `DEFAULT_INTERVAL`, so
    /// that is theirs. An opt-in (a URL, the services, the mounts, a Down
    /// limit that is unset) has none. An unmatched field panics, so a new
    /// one can't skip its default.
    #[test]
    fn manifest_defaults_are_the_metric_defaults() {
        use std::time::Duration;

        use beacon_core::plugin::default_parses;
        use humantime::format_duration;

        use crate::metrics::cpu::CpuConfig;
        use crate::metrics::disk_io::DiskIoConfig;
        use crate::metrics::disk_space::DiskSpaceConfig;
        use crate::metrics::exporter::{self, ExporterConfig};
        use crate::metrics::memory::MemoryConfig;
        use crate::metrics::service::{self, ServiceConfig};
        use crate::metrics::traffic::TrafficConfig;

        let duration = |d: Duration| Some(format_duration(d).to_string());
        let opt_duration = |d: Option<Duration>| d.map(|d| format_duration(d).to_string());
        let (exp, cpu, memory) = (
            ExporterConfig::default(),
            CpuConfig::default(),
            MemoryConfig::default(),
        );
        let (disk, disk_io, svc, traffic) = (
            DiskSpaceConfig::default(),
            DiskIoConfig::default(),
            ServiceConfig::default(),
            TrafficConfig::default(),
        );
        for field in manifest().settings_schema {
            let expected = match (field.metric_id.as_str(), field.key.as_str()) {
                ("exporter", "url") => exp.url.clone(),
                ("exporter", "interval") => {
                    duration(exp.interval.unwrap_or(exporter::DEFAULT_INTERVAL))
                }
                ("exporter", "degraded_above") => opt_duration(exp.degraded_above),
                ("cpu", "interval") => duration(cpu.interval),
                ("cpu", "degraded_above") => Some(cpu.degraded_above.to_string()),
                ("cpu", "down_above") => cpu.down_above.map(|n| n.to_string()),
                ("memory", "interval") => duration(memory.interval),
                ("memory", "degraded_above") => Some(memory.degraded_above.to_string()),
                ("memory", "down_above") => memory.down_above.map(|n| n.to_string()),
                ("disk_space", "interval") => duration(disk.interval),
                ("disk_space", "degraded_above") => Some(disk.degraded_above.to_string()),
                ("disk_space", "down_above") => Some(disk.down_above.to_string()),
                ("disk_space", "fill_warning") => duration(disk.fill_warning),
                ("disk_space", "mounts") => disk.mounts.clone(),
                ("disk_io", "interval") => duration(disk_io.interval),
                ("disk_io", "degraded_above") => Some(disk_io.degraded_above.to_string()),
                ("disk_io", "down_above") => disk_io.down_above.map(|n| n.to_string()),
                ("service", "names") => svc.names.clone(),
                ("service", "interval") => {
                    duration(svc.interval.unwrap_or(service::DEFAULT_INTERVAL))
                }
                ("traffic", "url") => traffic.url.clone(),
                ("traffic", "counter") => Some(traffic.counter.clone()),
                ("traffic", "status_label") => Some(traffic.status_label.clone()),
                ("traffic", "error_degraded_pct") => Some(traffic.error_degraded_pct.to_string()),
                ("traffic", "error_down_pct") => Some(traffic.error_down_pct.to_string()),
                ("traffic", "min_requests") => Some(traffic.min_requests.to_string()),
                ("traffic", "interval") => duration(traffic.interval),
                (metric, key) => panic!("{metric}.{key} has no expected default"),
            };
            assert_eq!(field.default, expected, "{}.{}", field.metric_id, field.key);
            assert!(default_parses(&field), "{}.{}", field.metric_id, field.key);
        }
        // Pinned as humantime prints it, so a change of format shows here.
        let fill = manifest()
            .settings_schema
            .into_iter()
            .find(|f| f.metric_id == "disk_space" && f.key == "fill_warning")
            .and_then(|f| f.default);
        assert_eq!(fill.as_deref(), Some("1day"));
    }
}
