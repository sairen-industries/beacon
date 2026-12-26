#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Proxmox-backed host telemetry for targets linked to a guest or node.
//!
//! Rationale: a target with a Proxmox scope and no exporter URL gets live
//! CPU, memory and disk figures from Proxmox without installing an agent.
//! An exporter URL always wins when both are configured. Stopped guests and
//! QEMU guests without disk stats are Skipped honestly, never fake zeros.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::diagnosis::{GuestKind, ScopeItem};
use beacon_core::domain::{Address, Outcome, Target, TargetId};
use beacon_core::plugin::{Metric, Plugin};
use beacon_core::proxmox_telemetry::{ProxmoxSnapshot, ProxmoxTelemetry};
use beacon_plugin_host::metrics::cpu::CpuMetric;
use beacon_plugin_host::metrics::disk_space::DiskSpaceMetric;
use beacon_plugin_host::metrics::memory::MemoryMetric;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, TestServer};
use beacon_plugin_host::HostPlugin;
use chrono::{TimeDelta, Utc};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Debug)]
struct FakeProxmox {
    result: Mutex<Result<ProxmoxSnapshot, String>>,
    calls: AtomicUsize,
}

impl FakeProxmox {
    fn new(result: Result<ProxmoxSnapshot, String>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ProxmoxTelemetry for FakeProxmox {
    async fn read_guest(
        &self,
        _node: &str,
        _kind: GuestKind,
        _vmid: u32,
    ) -> Result<ProxmoxSnapshot, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.lock().unwrap().clone()
    }

    async fn read_node(&self, _node: &str) -> Result<ProxmoxSnapshot, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.lock().unwrap().clone()
    }
}

fn snapshot(running: bool, cpu_pct: Option<f64>) -> ProxmoxSnapshot {
    ProxmoxSnapshot {
        at: Utc::now(),
        took: Duration::from_millis(5),
        running,
        cpu_pct,
        mem_used_bytes: Some(3 * 1024 * 1024 * 1024),
        mem_total_bytes: Some(4 * 1024 * 1024 * 1024),
        disk_used_bytes: Some(90 * 1024 * 1024 * 1024),
        disk_total_bytes: Some(100 * 1024 * 1024 * 1024),
        mem_unavailable: None,
        disk_unavailable: None,
        label: "CT 101".into(),
    }
}

fn target_with_scope(name: &str, scope: ScopeItem, url_target: bool) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    if url_target {
        t.address = Address::Url("https://app.example.com/".parse().unwrap());
    } else {
        t.address = Address::Host {
            host: beacon_core::config::parse_host("db.internal").unwrap(),
            port: None,
        };
    }
    t.scope.items.push(scope);
    t
}

fn guest_scope() -> ScopeItem {
    ScopeItem::Guest {
        node: "pve1".into(),
        kind: GuestKind::Ct,
        vmid: 101,
    }
}

fn node_scope() -> ScopeItem {
    ScopeItem::Node {
        node: "pve1".into(),
    }
}

fn with_host_settings(target: &mut Target, metric: &str, table: &str) {
    let host = target.settings.entry("host".into()).or_default();
    host.insert(metric.to_string(), toml::from_str(table).unwrap());
}

fn metric_by_id(plugin: &HostPlugin, id: &str) -> Arc<dyn Metric> {
    plugin
        .metrics()
        .into_iter()
        .find(|m| m.id() == id)
        .unwrap_or_else(|| panic!("no metric {id}"))
}

#[tokio::test]
async fn proxmox_backed_cpu_memory_and_disk_emit_standard_samples() {
    let fake = FakeProxmox::new(Ok(snapshot(true, Some(42.0))));
    let plugin = HostPlugin::with_proxmox(Some(fake.clone()));
    let mut target = target_with_scope("app", guest_scope(), true);
    with_host_settings(&mut target, "cpu", "degraded_above = 40");

    let cpu = metric_by_id(&plugin, "cpu");
    assert!(cpu.applies_to(&target));
    assert!(cpu.prepare(&target).is_ok());
    let m = cpu.probe(&target).await;
    assert!(
        matches!(m.outcome, Outcome::Degraded { .. }),
        "{:?}",
        m.outcome
    );
    assert_eq!(m.samples, vec![("cpu_pct".to_string(), 42.0)]);

    let memory = metric_by_id(&plugin, "memory");
    assert!(memory.applies_to(&target));
    assert!(memory.prepare(&target).is_ok());
    let m = memory.probe(&target).await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(m.samples.len(), 2);
    assert_eq!(m.samples[0].0, "used_pct");
    assert!((m.samples[0].1 - 75.0).abs() < 1e-9);
    assert_eq!(m.samples[1].0, "available_bytes");
    assert_eq!(m.samples[1].1, GIB);

    let disk = metric_by_id(&plugin, "disk_space");
    assert!(disk.applies_to(&target));
    assert!(disk.prepare(&target).is_ok());
    let m = disk.probe(&target).await;
    assert!(
        matches!(m.outcome, Outcome::Degraded { .. }),
        "{:?}",
        m.outcome
    );
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["used_pct", "free_bytes"]);
    assert!((m.samples[0].1 - 90.0).abs() < 1e-9);
    assert_eq!(m.samples[1].1, 10.0 * GIB);
    assert_eq!(fake.calls(), 3, "each metric reads through Proxmox");
}

#[tokio::test]
async fn proxmox_node_scope_reads_node_status() {
    let fake = FakeProxmox::new(Ok(snapshot(true, Some(12.5))));
    let plugin = HostPlugin::with_proxmox(Some(fake.clone()));
    let target = target_with_scope("pve", node_scope(), false);
    let cpu = metric_by_id(&plugin, "cpu");
    assert!(cpu.applies_to(&target));
    let m = cpu.probe(&target).await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(m.samples, vec![("cpu_pct".to_string(), 12.5)]);
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn node_exporter_takes_precedence_over_proxmox() {
    let fake = FakeProxmox::new(Ok(snapshot(true, Some(99.0))));
    let plugin = HostPlugin::with_proxmox(Some(fake.clone()));
    let fixture = std::fs::read_to_string(format!(
        "{}/tests/fixtures/node_linux.prom",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let server = TestServer::start(move |_| prom(&fixture)).await;
    let mut target = target_with_scope("db", guest_scope(), false);
    let mut tables = BTreeMap::new();
    tables.insert(
        "exporter".to_string(),
        toml::from_str(&format!("url = \"{}\"", server.url("/metrics"))).unwrap(),
    );
    target.settings.insert("host".into(), tables);

    let memory = metric_by_id(&plugin, "memory");
    assert!(memory.applies_to(&target));
    let m = memory.probe(&target).await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(m.samples.len(), 2);
    assert_eq!(
        fake.calls(),
        0,
        "Proxmox is never read when exporter.url is set"
    );
}

#[tokio::test]
async fn stopped_guest_is_skipped_for_all_three_metrics() {
    let fake = FakeProxmox::new(Ok(snapshot(false, Some(0.0))));
    let plugin = HostPlugin::with_proxmox(Some(fake.clone()));
    let target = target_with_scope("app", guest_scope(), true);
    for id in ["cpu", "memory", "disk_space"] {
        let metric = metric_by_id(&plugin, id);
        let m = metric.probe(&target).await;
        assert_eq!(
            m.outcome,
            Outcome::Skipped {
                reason: "guest is stopped".into()
            },
            "{id}"
        );
        assert!(m.samples.is_empty(), "{id}");
    }
}

#[tokio::test]
async fn qemu_without_disk_stats_is_skipped_on_disk_space() {
    let mut snap = snapshot(true, Some(10.0));
    snap.disk_total_bytes = None;
    snap.disk_used_bytes = None;
    let fake = FakeProxmox::new(Ok(snap));
    let plugin = HostPlugin::with_proxmox(Some(fake));
    let target = target_with_scope("vm", guest_scope(), true);
    let disk = metric_by_id(&plugin, "disk_space");
    let m = disk.probe(&target).await;
    assert_eq!(
        m.outcome,
        Outcome::Skipped {
            reason: "proxmox reported no disk size for this guest".into()
        }
    );
    assert!(m.samples.is_empty());
}

#[tokio::test]
async fn qemu_unavailable_memory_and_disk_are_skipped_with_reasons() {
    let mut snap = snapshot(true, Some(0.0));
    snap.mem_used_bytes = None;
    snap.mem_total_bytes = Some(8_657_043_456);
    snap.mem_unavailable = Some(
        "proxmox does not report guest memory usage for QEMU VMs without ballooning/guest memory stats; install node_exporter for RAM metrics"
            .into(),
    );
    snap.disk_used_bytes = None;
    snap.disk_total_bytes = None;
    snap.disk_unavailable = Some(
        "proxmox does not report filesystem usage for QEMU VMs; install node_exporter for disk metrics"
            .into(),
    );
    let fake = FakeProxmox::new(Ok(snap));
    let plugin = HostPlugin::with_proxmox(Some(fake));
    let target = target_with_scope("vm", guest_scope(), true);

    let cpu = metric_by_id(&plugin, "cpu").probe(&target).await;
    assert_eq!(cpu.outcome, Outcome::Up { status: 0 });

    let memory = metric_by_id(&plugin, "memory").probe(&target).await;
    assert_eq!(
        memory.outcome,
        Outcome::Skipped {
            reason: "proxmox does not report guest memory usage for QEMU VMs without ballooning/guest memory stats; install node_exporter for RAM metrics".into()
        }
    );
    assert!(memory.samples.is_empty());

    let disk = metric_by_id(&plugin, "disk_space").probe(&target).await;
    assert_eq!(
        disk.outcome,
        Outcome::Skipped {
            reason: "proxmox does not report filesystem usage for QEMU VMs; install node_exporter for disk metrics".into()
        }
    );
    assert!(disk.samples.is_empty());
}

#[tokio::test]
async fn qemu_freemem_backed_memory_is_up_and_disk_is_skipped() {
    let mut snap = snapshot(true, Some(0.1));
    snap.mem_used_bytes = Some((6.0 * GIB) as u64);
    snap.mem_total_bytes = Some((8.0 * GIB) as u64);
    snap.disk_used_bytes = None;
    snap.disk_total_bytes = None;
    snap.disk_unavailable = Some(
        "proxmox does not report filesystem usage for QEMU VMs; install node_exporter for disk metrics"
            .into(),
    );
    let fake = FakeProxmox::new(Ok(snap));
    let plugin = HostPlugin::with_proxmox(Some(fake));
    let target = target_with_scope("vm", guest_scope(), true);

    let memory = metric_by_id(&plugin, "memory").probe(&target).await;
    assert_eq!(memory.outcome, Outcome::Up { status: 0 });
    assert_eq!(memory.samples.len(), 2);
    assert_eq!(memory.samples[0].0, "used_pct");
    assert!((memory.samples[0].1 - 75.0).abs() < 1e-9);
    assert_eq!(memory.samples[1].0, "available_bytes");
    assert_eq!(memory.samples[1].1, 2.0 * GIB);

    let disk = metric_by_id(&plugin, "disk_space").probe(&target).await;
    assert!(matches!(disk.outcome, Outcome::Skipped { .. }));
    assert!(disk.samples.is_empty());
}

#[tokio::test]
async fn proxmox_api_error_is_unmeasured() {
    let fake = FakeProxmox::new(Err("proxmox refused the API token (401)".into()));
    let plugin = HostPlugin::with_proxmox(Some(fake));
    let target = target_with_scope("app", guest_scope(), true);
    for id in ["cpu", "memory", "disk_space"] {
        let metric = metric_by_id(&plugin, id);
        let m = metric.probe(&target).await;
        assert_eq!(
            m.outcome,
            Outcome::Unmeasured {
                reason: "proxmox refused the API token (401)".into()
            },
            "{id}"
        );
    }
}

#[test]
fn unconfigured_proxmox_keeps_applicable_false() {
    let plugin = HostPlugin::new();
    let target = target_with_scope("app", guest_scope(), true);
    for id in ["cpu", "memory", "disk_space"] {
        assert!(!metric_by_id(&plugin, id).applies_to(&target), "{id}");
    }
}

#[tokio::test]
async fn proxmox_disk_space_feeds_the_fill_forecast() {
    let now = Utc::now();
    let mut snap = snapshot(true, Some(10.0));
    snap.at = now;
    snap.disk_total_bytes = Some((100.0 * GIB) as u64);
    snap.disk_used_bytes = Some((50.0 * GIB) as u64);
    let fake = FakeProxmox::new(Ok(snap));
    let disk = DiskSpaceMetric::with_proxmox(Arc::new(Scraper::new()), Some(fake));
    let target = target_with_scope("app", guest_scope(), true);
    let source = "proxmox:pve1/ct/101";
    for (minutes_ago, avail_gib) in [(60, 60.0), (45, 58.0), (30, 56.0), (15, 54.0), (5, 52.0)] {
        disk.history().add(
            &target.id,
            source,
            "CT 101",
            now - TimeDelta::minutes(minutes_ago),
            avail_gib * GIB,
        );
    }
    let m = disk.probe(&target).await;
    assert!(
        matches!(&m.outcome, Outcome::Degraded { status: 0, reason: Some(r) } if r.contains("will fill in")),
        "{:?}",
        m.outcome
    );
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["used_pct", "free_bytes", "hours_to_full"]);
    assert!(m.samples[2].1.is_finite() && m.samples[2].1 > 0.0);
}

#[tokio::test]
async fn direct_metric_constructors_still_work_without_proxmox() {
    let scraper = Arc::new(Scraper::new());
    let target = target_with_scope("app", guest_scope(), true);
    assert!(!CpuMetric::new(scraper.clone()).applies_to(&target));
    assert!(!MemoryMetric::new(scraper.clone()).applies_to(&target));
    assert!(!DiskSpaceMetric::new(scraper).applies_to(&target));
}
