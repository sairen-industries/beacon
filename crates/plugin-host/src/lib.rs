//! BEACON host plugin: resource checks read from standard exporters.
//!
//! Rationale: BEACON's other plugins see a server only from outside (does
//! the port open, does the site answer), but outages usually start inside:
//! a disk filling, memory running out, a CPU pinned, a crashed service,
//! errors climbing. Every server worth monitoring can already run a
//! Prometheus exporter (node_exporter, windows_exporter, nginx's, or the
//! app's own `/metrics`), so this plugin reads those rather than shipping
//! an agent of BEACON's own. Its metrics apply only to `Address::Host`
//! targets, and only once the target names its exporter.

pub mod evidence;
pub mod metrics;
pub mod parse;
pub mod scrape;
#[cfg(any(test, feature = "test-util"))]
pub mod test_server;
pub mod ui;

use std::sync::Arc;

use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::proxmox_telemetry::ProxmoxTelemetry;

/// Host checks. Builds its metrics once and hands the same instances out
/// on every [`Plugin::metrics`] call, as the other plugins do.
pub struct HostPlugin {
    metrics: Vec<Arc<dyn Metric>>,
    evidence: Arc<evidence::HostEvidence>,
}

impl HostPlugin {
    pub fn new() -> Self {
        Self::with_proxmox(None)
    }

    /// Build the host plugin with optional Proxmox telemetry for targets
    /// linked to a Proxmox guest or node and without an exporter URL.
    pub fn with_proxmox(proxmox: Option<Arc<dyn ProxmoxTelemetry>>) -> Self {
        let scraper = Arc::new(scrape::Scraper::new());
        Self {
            evidence: Arc::new(evidence::HostEvidence::new(scraper.clone())),
            metrics: vec![
                Arc::new(metrics::exporter::ExporterMetric::new(scraper.clone())),
                Arc::new(metrics::cpu::CpuMetric::with_proxmox(
                    scraper.clone(),
                    proxmox.clone(),
                )),
                Arc::new(metrics::memory::MemoryMetric::with_proxmox(
                    scraper.clone(),
                    proxmox.clone(),
                )),
                Arc::new(metrics::disk_space::DiskSpaceMetric::with_proxmox(
                    scraper.clone(),
                    proxmox.clone(),
                )),
                Arc::new(metrics::disk_io::DiskIoMetric::new(scraper.clone())),
                Arc::new(metrics::service::ServiceMetric::new(scraper.clone())),
                Arc::new(metrics::traffic::TrafficMetric::new(scraper)),
            ],
        }
    }
}

impl HostPlugin {
    /// Unit and container evidence for the cause verifier. It shares this
    /// plugin's scraper, so it reads the host target's own scrape slot.
    pub fn evidence(&self) -> Arc<evidence::HostEvidence> {
        self.evidence.clone()
    }
}

impl Default for HostPlugin {
    fn default() -> Self {
        Self::new()
    }
}

/// By hand: `dyn Metric` is not `Debug`.
impl std::fmt::Debug for HostPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostPlugin").finish_non_exhaustive()
    }
}

impl Plugin for HostPlugin {
    fn id(&self) -> &str {
        "host"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        self.metrics.clone()
    }

    /// None: no analyst reads host samples yet.
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }

    fn ui(&self) -> UiManifest {
        ui::manifest::manifest()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use beacon_core::plugin::FieldKind;

    use super::*;
    use crate::metrics::cpu::CpuConfig;
    use crate::metrics::disk_io::DiskIoConfig;
    use crate::metrics::disk_space::DiskSpaceConfig;
    use crate::metrics::exporter::ExporterConfig;
    use crate::metrics::memory::MemoryConfig;
    use crate::metrics::service::ServiceConfig;
    use crate::metrics::traffic::TrafficConfig;

    /// Deserialize `table` into `metric`'s settings type. Every metric has
    /// an arm; a manifest field whose metric has none fails here rather
    /// than go unchecked.
    fn accepts(metric: &str, table: toml::Value) -> Result<(), String> {
        match metric {
            "exporter" => table
                .try_into::<ExporterConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "cpu" => table
                .try_into::<CpuConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "memory" => table
                .try_into::<MemoryConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "disk_space" => table
                .try_into::<DiskSpaceConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "disk_io" => table
                .try_into::<DiskIoConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "service" => table
                .try_into::<ServiceConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "traffic" => table
                .try_into::<TrafficConfig>()
                .map(|_| ())
                .map_err(|e| e.to_string()),
            other => Err(format!(
                "no settings type for metric {other}: add it to accepts()"
            )),
        }
    }

    /// Sample values an operator could enter for a field of `kind`.
    fn samples_of(kind: &FieldKind) -> Vec<toml::Value> {
        match kind {
            FieldKind::Duration => vec![toml::Value::String("30s".into())],
            FieldKind::Integer { min, max } => {
                vec![toml::Value::Integer(*min), toml::Value::Integer(*max)]
            }
            FieldKind::Text => vec![toml::Value::String(
                "http://db.internal:9100/metrics".into(),
            )],
            FieldKind::Bool => vec![toml::Value::Boolean(true)],
        }
    }

    #[test]
    fn every_manifest_field_is_a_key_its_metric_accepts() {
        let plugin = HostPlugin::new();
        let manifest = plugin.ui();
        let metrics: Vec<String> = plugin
            .metrics()
            .iter()
            .map(|m| m.id().to_string())
            .collect();
        assert!(!metrics.is_empty(), "the plugin lists no metric");

        // Spec §1: every metric's table accepts `interval`, so the form
        // offers it for each one.
        for metric in &metrics {
            assert!(
                manifest
                    .settings_schema
                    .iter()
                    .any(|f| &f.metric_id == metric && f.key == "interval"),
                "{metric} has no interval field in the manifest"
            );
        }

        for field in &manifest.settings_schema {
            assert!(
                metrics.contains(&field.metric_id),
                "field {} names metric {}, which the plugin does not list",
                field.key,
                field.metric_id
            );
            for value in samples_of(&field.kind) {
                let mut table = toml::Table::new();
                table.insert(field.key.clone(), value.clone());
                accepts(&field.metric_id, toml::Value::Table(table)).unwrap_or_else(|e| {
                    panic!(
                        "[host.{}] rejects its field {} = {value}: {e}",
                        field.metric_id, field.key
                    )
                });
            }
        }
    }
}
