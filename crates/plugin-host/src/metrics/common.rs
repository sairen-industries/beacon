//! What every host metric shares: settings, the opt-in, and outcomes.
//!
//! Rationale: seven metrics read one exporter (spec §1, §4), and each
//! must agree on the same few things or the plugin contradicts itself.
//! Whether a target has opted in is one predicate, [`has_exporter`], so a
//! metric cannot run where `exporter` does not. A failed shared scrape is
//! one Skipped outcome, [`no_scrape`], so the outage pages once, from
//! `exporter`. The waiting and counter-reset outcomes are `Skipped`, never
//! `Unmeasured`, since an Unmeasured streak opens a BEACON fault alert and
//! a first sample is nobody's fault. The platform is read from which
//! families a scrape carries, never configured, so it cannot be set wrong.
//!
//! The opt-in is the `url` key being set, not being valid: a mistyped URL
//! (`db.internal:9100`, no scheme), or an `exporter` value that is not a
//! table at all, must reach `prepare`, which refuses it loudly, rather
//! than make the host checks silently not apply.

use std::sync::Arc;
use std::time::Duration;

use beacon_core::diagnosis::{GuestKind, ScopeItem};
use beacon_core::domain::{Address, Outcome, Target};
use beacon_core::plugin::Measurement;
use beacon_core::proxmox_telemetry::{ProxmoxSnapshot, ProxmoxTelemetry};
use serde::de::DeserializeOwned;
use url::Url;

use crate::metrics::exporter::ExporterConfig;
use crate::parse::Families;

/// This plugin's id, the first key of every host settings table.
pub const PLUGIN: &str = "host";

/// This metric's settings table as `T`, or `T::default()` when absent.
///
/// A malformed table is an error naming it, never a fallback to the
/// defaults, which would judge the host against thresholds the operator
/// did not ask for.
pub fn settings<T: DeserializeOwned + Default>(target: &Target, metric: &str) -> Result<T, String> {
    match target.metric_settings(PLUGIN, metric) {
        Some(value) => value
            .clone()
            .try_into()
            .map_err(|e| format!("invalid [target.settings.{PLUGIN}.{metric}]: {e}")),
        None => Ok(T::default()),
    }
}

/// An exporter or traffic URL as the operator wrote it: http or https,
/// with a host and no username or password. The error never repeats the
/// URL, which may carry a password.
pub fn check_url(raw: &str) -> Result<Url, String> {
    let lower = raw.trim_start().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("exporter url must start with http:// or https://".into());
    }
    // `url::ParseError`'s text names the fault, never the input.
    let url = Url::parse(raw.trim()).map_err(|e| format!("exporter url is not valid: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("exporter url must not carry a username or password".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("exporter url must name a host".into());
    }
    Ok(url)
}

/// Whether `target` is a host target whose `[host.exporter]` table sets
/// a `url` key, valid or not. An `exporter` value that is not a table
/// (`exporter = "http://..."`) counts too, so `settings` refuses it in
/// `prepare`. Every address kind is named, with no `_ =>` arm, so a new
/// kind must decide here.
fn opted_in(target: &Target) -> bool {
    match &target.address {
        Address::Host { .. } => match target.metric_settings(PLUGIN, "exporter") {
            Some(toml::Value::Table(table)) => table.contains_key("url"),
            Some(_) => true,
            None => false,
        },
        Address::Url(_) => false,
        Address::Heartbeat { .. } => false,
    }
}

/// The target's exporter URL, when it is a host target whose
/// `[host.exporter] url` is set and valid (`prepare` reports an invalid one).
pub fn exporter_url(target: &Target) -> Option<Url> {
    if !opted_in(target) {
        return None;
    }
    let config: ExporterConfig = settings(target, "exporter").ok()?;
    check_url(config.url.as_deref()?).ok()
}

/// True for a host target with an exporter URL set: the host checks'
/// opt-in. A set but invalid URL counts, so `prepare` can refuse it.
pub fn has_exporter(target: &Target) -> bool {
    opted_in(target)
}

/// A target's Proxmox scope item, when Proxmox telemetry may supply its host metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxmoxTarget {
    Guest {
        node: String,
        kind: GuestKind,
        vmid: u32,
    },
    Node {
        node: String,
    },
}

impl ProxmoxTarget {
    /// Stable history source key for this guest/node.
    pub fn source_key(&self) -> String {
        match self {
            ProxmoxTarget::Guest { node, kind, vmid } => {
                format!("proxmox:{node}/{}/{vmid}", kind.tag())
            }
            ProxmoxTarget::Node { node } => format!("proxmox:node/{node}"),
        }
    }
}

/// The Proxmox guest or node behind `target`, when no exporter URL is set.
/// `node_exporter` always wins when configured.
pub fn proxmox_target(target: &Target) -> Option<ProxmoxTarget> {
    if has_exporter(target) {
        return None;
    }
    if !matches!(target.address, Address::Host { .. } | Address::Url(_)) {
        return None;
    }
    for item in &target.scope.items {
        match item {
            ScopeItem::Guest { node, kind, vmid } => {
                return Some(ProxmoxTarget::Guest {
                    node: node.clone(),
                    kind: *kind,
                    vmid: *vmid,
                });
            }
            ScopeItem::Node { node } => {
                return Some(ProxmoxTarget::Node { node: node.clone() });
            }
            ScopeItem::Unit { .. } | ScopeItem::Container { .. } => {}
        }
    }
    None
}

/// Read one snapshot for `target` through `proxmox`.
pub async fn read_proxmox(
    proxmox: &Arc<dyn ProxmoxTelemetry>,
    target: &Target,
) -> Result<ProxmoxSnapshot, String> {
    match proxmox_target(target) {
        Some(ProxmoxTarget::Guest { node, kind, vmid }) => {
            proxmox.read_guest(&node, kind, vmid).await
        }
        Some(ProxmoxTarget::Node { node }) => proxmox.read_node(&node).await,
        None => Err(NO_EXPORTER_URL.to_string()),
    }
}

/// Why a scrape from neither exporter cannot be read (spec §4).
pub const NO_PLATFORM: &str = "the scrape has neither node_exporter nor windows_exporter metrics";

/// Why a reader has no URL to scrape; `prepare` refuses such a target.
pub const NO_EXPORTER_URL: &str = "no valid [target.settings.host.exporter] url";

/// `outcome` with no latency and no samples.
pub fn outcome_only(outcome: Outcome) -> Measurement {
    Measurement {
        outcome,
        latency: None,
        samples: Vec::new(),
    }
}

/// Unmeasured with `reason`: BEACON cannot measure this.
pub fn unmeasured(reason: impl Into<String>) -> Measurement {
    outcome_only(Outcome::Unmeasured {
        reason: reason.into(),
    })
}

/// Unmeasured for settings `prepare` should have refused (`why`), which a
/// probe can meet only if the settings changed under it.
pub fn not_prepared(why: &str) -> Measurement {
    unmeasured(format!("{why}; prepare() should have rejected this target"))
}

pub fn skipped(reason: &str) -> Measurement {
    outcome_only(Outcome::Skipped {
        reason: reason.to_string(),
    })
}

/// The Skipped outcome for a metric whose shared scrape failed: the
/// outage is `exporter`'s to report, and one cause pages once.
pub fn no_scrape() -> Measurement {
    skipped("no scrape: the exporter check reports why")
}

/// The Skipped outcome while a counter needs a second sample.
pub fn waiting() -> Measurement {
    skipped("waiting for a second sample")
}

/// The Skipped outcome after a counter went down (an exporter restart).
pub fn counter_reset() -> Measurement {
    skipped("counter reset; waiting for a second sample")
}

/// Unmeasured naming what the exporter must serve: BEACON cannot measure
/// this as configured, which a BEACON fault alert honestly says.
pub fn missing(what: &str) -> Measurement {
    unmeasured(what)
}

/// Which exporter produced a scrape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    NodeLinux,
    NodeDarwin,
    Windows,
}

/// Which exporter produced `families`, from the families alone.
///
/// node_exporter on macOS has no `iowait` CPU mode and reports memory as
/// `node_memory_total_bytes` (Linux's is `node_memory_MemTotal_bytes`).
/// Neither prefix (an app's or nginx's endpoint) is `None`.
pub fn platform(families: &Families) -> Option<Platform> {
    if families.has_prefix("node_") {
        let has_iowait = families
            .get("node_cpu_seconds_total")
            .iter()
            .any(|s| s.labels.get("mode").is_some_and(|m| m == "iowait"));
        if !has_iowait && families.has("node_memory_total_bytes") {
            Some(Platform::NodeDarwin)
        } else {
            Some(Platform::NodeLinux)
        }
    } else if families.has_prefix("windows_") {
        Some(Platform::Windows)
    } else {
        None
    }
}

/// How old a shared scrape a reader may take: half the interval core
/// runs it at, so a tick reads the exporter's scrape of that tick. Core
/// runs a zero `interval` at the metric's default
/// (`Target::resolve_metric_interval`), so a zero one here is the default
/// too, not a window of nothing that would scrape again every tick.
pub fn reuse_window(interval: Duration, default: Duration) -> Duration {
    if interval.is_zero() {
        default / 2
    } else {
        interval / 2
    }
}

/// A percentage as one-decimal text ("97.3"), never "-0.0".
pub fn pct(value: f64) -> String {
    let text = format!("{value:.1}");
    if text == "-0.0" {
        "0.0".to_string()
    } else {
        text
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use beacon_core::domain::{Address, HeartbeatToken};

    use super::*;
    use crate::metrics::exporter::ExporterConfig;

    fn fixture(name: &str) -> Families {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        Families::parse(&text)
    }

    /// A host target, with `block` as its `[host.exporter]` table.
    fn host(block: Option<&str>) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.name = "db".into();
        t.address = Address::Host {
            host: beacon_core::config::parse_host("db.internal").unwrap(),
            port: None,
        };
        if let Some(block) = block {
            with_exporter_block(&mut t, block);
        }
        t
    }

    fn with_exporter_block(t: &mut Target, block: &str) {
        let value: toml::Value = toml::from_str(block).unwrap();
        t.settings.insert(
            "host".into(),
            BTreeMap::from([("exporter".to_string(), value)]),
        );
    }

    #[test]
    fn a_url_without_a_scheme_is_refused() {
        // Review Focus 1: typed the way people type it, no scheme.
        for raw in [
            "db.internal:9100",
            "ftp://x",
            "db.internal:9100/metrics",
            "",
        ] {
            assert_eq!(
                check_url(raw),
                Err("exporter url must start with http:// or https://".to_string()),
                "{raw:?}"
            );
        }
        let ok = check_url("http://db.internal:9100/metrics").unwrap();
        assert_eq!(ok.as_str(), "http://db.internal:9100/metrics");
        assert!(check_url("HTTPS://db.internal:9182/metrics").is_ok());
    }

    #[test]
    fn a_url_with_credentials_is_refused() {
        for raw in [
            "http://admin:hunter2@db.internal:9100/metrics",
            "https://admin@db.internal:9100/metrics",
            "http://:hunter2@db.internal:9100/metrics",
        ] {
            let err = check_url(raw).expect_err(raw);
            assert_eq!(
                err, "exporter url must not carry a username or password",
                "{raw}"
            );
            assert!(!err.contains("hunter2"));
        }
    }

    #[test]
    fn has_exporter_needs_a_host_target_and_a_url() {
        let block = "url = \"http://db.internal:9100/metrics\"";

        let mut url_target = beacon_core::testing::sample_target();
        with_exporter_block(&mut url_target, block);
        assert!(!has_exporter(&url_target), "a URL target is web-vitals'");
        assert_eq!(exporter_url(&url_target), None);

        let mut heartbeat = beacon_core::testing::sample_target();
        heartbeat.address = Address::Heartbeat {
            token: HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA").unwrap(),
        };
        with_exporter_block(&mut heartbeat, block);
        assert!(!has_exporter(&heartbeat), "a heartbeat has no exporter");

        assert!(
            !has_exporter(&host(None)),
            "no host settings: ping and port only"
        );
        assert!(
            !has_exporter(&host(Some("interval = \"1m\""))),
            "a table without a url has not opted in"
        );

        let with_url = host(Some(block));
        assert!(has_exporter(&with_url));
        assert_eq!(
            exporter_url(&with_url).map(|u| u.to_string()),
            Some("http://db.internal:9100/metrics".to_string())
        );

        // A url that is set but wrong still opts in, so that `prepare`
        // runs and refuses it loudly; there is no URL to scrape.
        let bad = host(Some("url = \"db.internal:9100\""));
        assert!(has_exporter(&bad));
        assert_eq!(exporter_url(&bad), None);

        // `exporter = "http://..."` (a bare value, not a table) is a
        // mistyped opt-in too: it must opt in so `prepare` refuses it,
        // never make the host checks silently not apply.
        let mut bare = host(None);
        bare.settings.insert(
            "host".into(),
            BTreeMap::from([(
                "exporter".to_string(),
                toml::Value::String("http://db.internal:9100/metrics".into()),
            )]),
        );
        assert!(has_exporter(&bare), "a non-table exporter value opts in");
        assert_eq!(exporter_url(&bare), None);
        let err = settings::<ExporterConfig>(&bare, "exporter").expect_err("not a table");
        assert!(
            err.starts_with("invalid [target.settings.host.exporter]: "),
            "{err}"
        );
    }

    #[test]
    fn settings_reads_the_table_or_the_defaults() {
        let none: ExporterConfig = settings(&host(None), "exporter").unwrap();
        assert_eq!(none.url, None);
        assert_eq!(none.interval, None);

        let set: ExporterConfig = settings(
            &host(Some("url = \"http://x:9100/metrics\"\ninterval = \"1m\"")),
            "exporter",
        )
        .unwrap();
        assert_eq!(set.url.as_deref(), Some("http://x:9100/metrics"));
        assert_eq!(set.interval, Some(std::time::Duration::from_secs(60)));

        let err = settings::<ExporterConfig>(&host(Some("urll = \"http://x\"")), "exporter")
            .expect_err("an unknown key");
        assert!(
            err.starts_with("invalid [target.settings.host.exporter]: "),
            "{err}"
        );
    }

    #[test]
    fn platform_detects_each_fixture() {
        let cases = [
            ("node_linux.prom", Some(Platform::NodeLinux)),
            ("node_linux_systemd.prom", Some(Platform::NodeLinux)),
            ("node_darwin.prom", Some(Platform::NodeDarwin)),
            ("windows_v031.prom", Some(Platform::Windows)),
            ("windows_v028.prom", Some(Platform::Windows)),
            ("nginx_stub.prom", None),
            ("promhttp_app.prom", None),
            ("otel_app.prom", None),
            ("edge_cases.prom", None),
        ];
        for (name, expected) in cases {
            assert_eq!(platform(&fixture(name)), expected, "{name}");
        }
    }

    #[test]
    fn pct_rounds_to_one_decimal() {
        assert_eq!(pct(97.34), "97.3");
        assert_eq!(pct(97.36), "97.4");
        assert_eq!(pct(43.0), "43.0");
        assert_eq!(pct(100.0), "100.0");
        assert_eq!(pct(0.0), "0.0");
        assert_eq!(pct(-0.04), "0.0", "never a negative zero");
    }

    #[test]
    fn the_shared_outcomes_carry_their_reasons() {
        let skipped = |reason: &str| Outcome::Skipped {
            reason: reason.to_string(),
        };
        assert_eq!(
            no_scrape().outcome,
            skipped("no scrape: the exporter check reports why")
        );
        assert_eq!(waiting().outcome, skipped("waiting for a second sample"));
        assert_eq!(
            counter_reset().outcome,
            skipped("counter reset; waiting for a second sample")
        );
        assert_eq!(
            missing("no windows_service_state in the scrape").outcome,
            Outcome::Unmeasured {
                reason: "no windows_service_state in the scrape".to_string()
            }
        );
        for m in [no_scrape(), waiting(), counter_reset(), missing("x")] {
            assert_eq!(m.latency, None);
            assert!(m.samples.is_empty());
        }
    }
}
