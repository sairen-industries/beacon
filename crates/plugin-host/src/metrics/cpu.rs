//! The `cpu` metric: how busy the CPUs were between two scrapes.
//!
//! Rationale (spec §5): exporters serve CPU time as counters of seconds
//! per CPU and mode since boot, so one scrape says nothing about now; the
//! busy share is the change in non-idle time over the change in all time
//! between two scrapes. Linux's `iowait` is time a CPU sat idle waiting
//! on a disk, so it counts as idle there: a host waiting on its disk is not
//! CPU-bound, and `disk_io` reports the disk. macOS has no `iowait`, and
//! windows_exporter's modes have no equivalent, so `idle` alone is idle.
//!
//! Only CPUs present in both scrapes count, so a CPU going offline or
//! coming online never reads as a drop or a spike. A counter that went
//! backwards (a reboot) cannot be judged, nor can a first sample, nor a
//! failed scrape: all three are Skipped, never Down, and the pair starts
//! again. It is Down only when the operator sets `down_above`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use beacon_core::proxmox_telemetry::ProxmoxTelemetry;
use serde::Deserialize;

use crate::metrics::common::{
    counter_reset, exporter_url, has_exporter, missing, no_scrape, not_prepared, pct, platform,
    proxmox_target, read_proxmox, reuse_window, settings, skipped, unmeasured, waiting, Platform,
    NO_EXPORTER_URL, NO_PLATFORM,
};
use crate::metrics::readings::Readings;
use crate::parse::Families;
use crate::scrape::Scraper;

/// How often CPU is read unless the target says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// Why `cpu_times` found nothing to read.
const MISSING: &str = "the scrape has no node_cpu_seconds_total or windows_cpu_time_total";

/// Per CPU (label `cpu` or `core`): (busy seconds, total seconds).
pub type CpuTimes = BTreeMap<String, (f64, f64)>;

/// Read CPU times; Err is the `missing` text.
///
/// Busy is every mode but the idle ones; total is every mode. A CPU with
/// a value that is not finite is left out whole, since part of its time
/// would read as a counter going backwards.
pub fn cpu_times(families: &Families, platform: Platform) -> Result<CpuTimes, String> {
    let (family, label, idle): (&str, &str, &[&str]) = match platform {
        Platform::NodeLinux => ("node_cpu_seconds_total", "cpu", &["idle", "iowait"]),
        Platform::NodeDarwin => ("node_cpu_seconds_total", "cpu", &["idle"]),
        Platform::Windows => ("windows_cpu_time_total", "core", &["idle"]),
    };
    let mut times = CpuTimes::new();
    let mut broken = Vec::new();
    for sample in families.get(family) {
        let (Some(cpu), Some(mode)) = (sample.labels.get(label), sample.labels.get("mode")) else {
            continue;
        };
        if !sample.value.is_finite() {
            broken.push(cpu.clone());
            continue;
        }
        let (busy, total) = times.entry(cpu.clone()).or_insert((0.0, 0.0));
        *total += sample.value;
        if !idle.contains(&mode.as_str()) {
            *busy += sample.value;
        }
    }
    for cpu in broken {
        times.remove(&cpu);
    }
    if times.is_empty() {
        Err(MISSING.to_string())
    } else {
        Ok(times)
    }
}

/// Busy % between two readings over CPUs present in both; None when a
/// counter went backwards (reset) or no time passed.
pub fn busy_pct(prev: &CpuTimes, cur: &CpuTimes) -> Option<f64> {
    let mut busy = 0.0;
    let mut total = 0.0;
    for (cpu, (cur_busy, cur_total)) in cur {
        let Some((prev_busy, prev_total)) = prev.get(cpu) else {
            continue;
        };
        if cur_busy < prev_busy || cur_total < prev_total {
            return None;
        }
        busy += cur_busy - prev_busy;
        total += cur_total - prev_total;
    }
    if total > 0.0 {
        Some((busy / total * 100.0).clamp(0.0, 100.0))
    } else {
        None
    }
}

/// `[target.settings.host.cpu]`.
///
/// `deny_unknown_fields`: a typo'd `degraded_abve` must fail `prepare`
/// loudly, not leave the operator's limit at its default.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CpuConfig {
    /// How often to read CPU; 30s when unset. The scrape it reads may be
    /// up to half this old, so a tick shares the exporter's scrape.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Degraded at or above this busy %; 90 by default.
    pub degraded_above: u8,
    /// Down at or above this busy %; unset by default.
    pub down_above: Option<u8>,
}

impl Default for CpuConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            degraded_above: 90,
            down_above: None,
        }
    }
}

/// `[host.cpu]` as `prepare` accepts it: each threshold 1–100.
fn config(target: &Target) -> Result<CpuConfig, String> {
    let config: CpuConfig = settings(target, "cpu")?;
    let out_of_range =
        |key: &str| format!("invalid [target.settings.host.cpu]: {key} must be between 1 and 100");
    if !(1..=100).contains(&config.degraded_above) {
        return Err(out_of_range("degraded_above"));
    }
    if config.down_above.is_some_and(|d| !(1..=100).contains(&d)) {
        return Err(out_of_range("down_above"));
    }
    Ok(config)
}

/// Up, Degraded or Down for `busy` %, by the operator's thresholds.
fn judge(busy: f64, config: &CpuConfig) -> Outcome {
    if config.down_above.is_some_and(|d| busy >= f64::from(d)) {
        Outcome::Down {
            reason: DownReason::Check(format!("CPU {}% busy", pct(busy))),
        }
    } else if busy >= f64::from(config.degraded_above) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!("CPU {}% busy", pct(busy))),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Reads CPU busy time from the shared scrape.
pub struct CpuMetric {
    scraper: Arc<Scraper>,
    readings: Readings<CpuTimes>,
    proxmox: Option<Arc<dyn ProxmoxTelemetry>>,
}

impl CpuMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self::with_proxmox(scraper, None)
    }

    pub fn with_proxmox(scraper: Arc<Scraper>, proxmox: Option<Arc<dyn ProxmoxTelemetry>>) -> Self {
        Self {
            scraper,
            readings: Readings::new(),
            proxmox,
        }
    }
}

/// By hand, to name the metric without printing its readings.
impl std::fmt::Debug for CpuMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpuMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new("cpu_pct", Unit::Percent, "CPU busy")];

#[async_trait]
impl Metric for CpuMetric {
    fn id(&self) -> &str {
        "cpu"
    }

    fn interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// An exporter-backed host target, or a Proxmox-scoped target when
    /// Proxmox telemetry is wired.
    fn applies_to(&self, target: &Target) -> bool {
        has_exporter(target) || (self.proxmox.is_some() && proxmox_target(target).is_some())
    }

    /// Only `[host.cpu]`: the exporter's own `prepare` checks its url.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        config(target).map(|_| ()).map_err(PrepareError)
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let config = match config(target) {
            Ok(config) => config,
            Err(e) => return not_prepared(&e),
        };
        if !has_exporter(target) {
            let Some(proxmox) = &self.proxmox else {
                return not_prepared(NO_EXPORTER_URL);
            };
            let snapshot = match read_proxmox(proxmox, target).await {
                Ok(snapshot) => snapshot,
                Err(msg) => return unmeasured(msg),
            };
            if !snapshot.running {
                return skipped("guest is stopped");
            }
            let Some(cpu) = snapshot.cpu_pct.filter(|v| v.is_finite()) else {
                return unmeasured(format!(
                    "proxmox reported no CPU usage for {}",
                    snapshot.label
                ));
            };
            let cpu = cpu.clamp(0.0, 100.0);
            return Measurement {
                outcome: judge(cpu, &config),
                latency: None,
                samples: vec![("cpu_pct".to_string(), cpu)],
            };
        }
        let Some(url) = exporter_url(target) else {
            return not_prepared(NO_EXPORTER_URL);
        };
        let scrape = match self
            .scraper
            .scrape_recent(
                &target.id,
                &url,
                target.timeout,
                reuse_window(config.interval, DEFAULT_INTERVAL),
            )
            .await
        {
            Ok(scrape) => scrape,
            Err(_) => {
                self.readings.clear(&target.id);
                return no_scrape();
            }
        };
        let times = match platform(&scrape.families)
            .ok_or_else(|| NO_PLATFORM.to_string())
            .and_then(|p| cpu_times(&scrape.families, p))
        {
            Ok(times) => times,
            Err(what) => {
                self.readings.clear(&target.id);
                return missing(&what);
            }
        };
        let Some((prev_at, prev)) =
            self.readings
                .swap(&target.id, url.as_str(), scrape.at, times.clone())
        else {
            return waiting();
        };
        if prev_at == scrape.at {
            // The same scrape twice (two ticks within its reuse window):
            // still one sample, so no pair to judge yet.
            return waiting();
        }
        let Some(busy) = busy_pct(&prev, &times) else {
            return counter_reset();
        };
        Measurement {
            outcome: judge(busy, &config),
            latency: None,
            samples: vec![("cpu_pct".to_string(), busy)],
        }
    }

    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        let busy = facts.samples.iter().find(|(n, _)| n == "cpu_pct");
        Some(match facts.change {
            AlertChange::Down | AlertChange::Degraded => match busy {
                Some((_, value)) => format!("{name}: CPU {}% busy", pct(*value)),
                None => format!("{name}: CPU is busy"),
            },
            AlertChange::Recovered | AlertChange::Improved => {
                format!("{name}: CPU is back to normal")
            }
        })
    }

    /// Drop the target's reading and its scrape slots.
    fn forget(&self, target: &TargetId) {
        self.readings.forget(target);
        self.scraper.forget(target);
    }
}
