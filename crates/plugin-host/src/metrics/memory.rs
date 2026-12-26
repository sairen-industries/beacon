//! The `memory` metric: how much of the host's memory is in use.
//!
//! Rationale (spec §5): "free" memory undercounts what a host can use,
//! since every OS fills spare memory with caches it gives back on demand.
//! Each exporter serves a figure for memory that can be handed out now,
//! so that is what is read: Linux's `MemAvailable`; macOS's free, inactive
//! and purgeable pages (a term the exporter omits counts 0); Windows'
//! available bytes, over its physical total, or over
//! `windows_cs_physical_memory_bytes` before windows_exporter v0.29
//! renamed it.
//!
//! One scrape is enough: these are gauges, so there is no pair to keep. A
//! zero total, a missing family, or a value that is not finite cannot be
//! judged, and reading it as 100% or 0% used would be a false alarm or a
//! missed one, so it is Unmeasured naming the families tried. A failed
//! scrape is Skipped: `exporter` reports that outage. It is Down only when
//! the operator sets `down_above`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use beacon_core::proxmox_telemetry::ProxmoxTelemetry;
use serde::Deserialize;

use crate::metrics::common::{
    exporter_url, has_exporter, missing, no_scrape, not_prepared, pct, platform, proxmox_target,
    read_proxmox, reuse_window, settings, skipped, unmeasured, Platform, NO_EXPORTER_URL,
    NO_PLATFORM,
};
use crate::parse::Families;
use crate::scrape::Scraper;

/// How often memory is read unless the target says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// Why a Linux scrape's memory cannot be read.
const LINUX_MISSING: &str = "no usable memory in the scrape: tried \
     node_memory_MemAvailable_bytes / node_memory_MemTotal_bytes";

/// Why a macOS scrape's memory cannot be read.
const DARWIN_MISSING: &str = "no usable memory in the scrape: tried \
     node_memory_free_bytes + node_memory_inactive_bytes + node_memory_purgeable_bytes \
     / node_memory_total_bytes";

/// Why a Windows scrape's memory cannot be read.
const WINDOWS_MISSING: &str = "no usable memory in the scrape: tried \
     windows_memory_available_bytes / windows_memory_physical_total_bytes \
     or windows_cs_physical_memory_bytes";

/// A gauge's value: `None` when absent, `Some(None)` when present but
/// not a finite number of bytes 0 or more.
fn gauge(families: &Families, name: &str) -> Option<Option<f64>> {
    families
        .get(name)
        .first()
        .map(|s| Some(s.value).filter(|v| v.is_finite() && *v >= 0.0))
}

/// A gauge that must be present and usable.
fn required(families: &Families, name: &str) -> Option<f64> {
    gauge(families, name).flatten()
}

/// (available bytes, total bytes); Err is the `missing` text.
///
/// The total must be above 0. An absent available term counts 0 on macOS
/// only, and only while at least one of its three terms is present.
pub fn available_and_total(families: &Families, platform: Platform) -> Result<(f64, f64), String> {
    let (read, why) = match platform {
        Platform::NodeLinux => (linux(families), LINUX_MISSING),
        Platform::NodeDarwin => (darwin(families), DARWIN_MISSING),
        Platform::Windows => (windows(families), WINDOWS_MISSING),
    };
    match read {
        Some((avail, total)) if total > 0.0 => Ok((avail, total)),
        _ => Err(why.to_string()),
    }
}

fn linux(families: &Families) -> Option<(f64, f64)> {
    Some((
        required(families, "node_memory_MemAvailable_bytes")?,
        required(families, "node_memory_MemTotal_bytes")?,
    ))
}

fn darwin(families: &Families) -> Option<(f64, f64)> {
    let mut avail = 0.0;
    let mut any = false;
    for name in [
        "node_memory_free_bytes",
        "node_memory_inactive_bytes",
        "node_memory_purgeable_bytes",
    ] {
        if let Some(value) = gauge(families, name) {
            avail += value?;
            any = true;
        }
    }
    if !any {
        return None;
    }
    Some((avail, required(families, "node_memory_total_bytes")?))
}

fn windows(families: &Families) -> Option<(f64, f64)> {
    let avail = required(families, "windows_memory_available_bytes")?;
    let total = match gauge(families, "windows_memory_physical_total_bytes") {
        Some(current) => current?,
        None => required(families, "windows_cs_physical_memory_bytes")?,
    };
    Some((avail, total))
}

/// Used % of `total` when `avail` is free, clamped to 0–100.
fn used_pct(avail: f64, total: f64) -> f64 {
    ((1.0 - avail / total) * 100.0).clamp(0.0, 100.0)
}

/// Bytes as binary units to one decimal ("1.2 GiB"), or whole bytes
/// under 1 KiB.
fn bytes(value: f64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if value < 1024.0 {
        return format!("{value:.0} B");
    }
    let mut scaled = value;
    let mut unit = UNITS[0];
    for u in UNITS {
        scaled /= 1024.0;
        unit = u;
        if scaled < 1024.0 {
            break;
        }
    }
    format!("{scaled:.1} {unit}")
}

/// `[target.settings.host.memory]`.
///
/// `deny_unknown_fields`: a typo'd `degraded_abve` must fail `prepare`
/// loudly, not leave the operator's limit at its default.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryConfig {
    /// How often to read memory; 30s when unset. The scrape it reads may
    /// be up to half this old, so a tick shares the exporter's scrape.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Degraded at or above this used %; 90 by default.
    pub degraded_above: u8,
    /// Down at or above this used %; unset by default.
    pub down_above: Option<u8>,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            degraded_above: 90,
            down_above: None,
        }
    }
}

/// `[host.memory]` as `prepare` accepts it: each threshold 1–100.
fn config(target: &Target) -> Result<MemoryConfig, String> {
    let config: MemoryConfig = settings(target, "memory")?;
    let out_of_range = |key: &str| {
        format!("invalid [target.settings.host.memory]: {key} must be between 1 and 100")
    };
    if !(1..=100).contains(&config.degraded_above) {
        return Err(out_of_range("degraded_above"));
    }
    if config.down_above.is_some_and(|d| !(1..=100).contains(&d)) {
        return Err(out_of_range("down_above"));
    }
    Ok(config)
}

/// Up, Degraded or Down for `used` %, by the operator's thresholds.
fn judge(used: f64, avail: f64, config: &MemoryConfig) -> Outcome {
    if config.down_above.is_some_and(|d| used >= f64::from(d)) {
        Outcome::Down {
            reason: DownReason::Check(format!(
                "memory {}% used ({} free)",
                pct(used),
                bytes(avail)
            )),
        }
    } else if used >= f64::from(config.degraded_above) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!(
                "memory {}% used ({} free)",
                pct(used),
                bytes(avail)
            )),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Reads memory in use from the shared scrape.
pub struct MemoryMetric {
    scraper: Arc<Scraper>,
    proxmox: Option<Arc<dyn ProxmoxTelemetry>>,
}

impl MemoryMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self::with_proxmox(scraper, None)
    }

    pub fn with_proxmox(scraper: Arc<Scraper>, proxmox: Option<Arc<dyn ProxmoxTelemetry>>) -> Self {
        Self { scraper, proxmox }
    }
}

/// By hand, to name the metric without printing its scraper.
impl std::fmt::Debug for MemoryMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("used_pct", Unit::Percent, "Memory used"),
    Sample::new("available_bytes", Unit::Bytes, "Memory available"),
];

#[async_trait]
impl Metric for MemoryMetric {
    fn id(&self) -> &str {
        "memory"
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

    /// Only `[host.memory]`: the exporter's own `prepare` checks its url.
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
            if let Some(reason) = snapshot.mem_unavailable {
                return skipped(&reason);
            }
            let (Some(used), Some(total)) = (snapshot.mem_used_bytes, snapshot.mem_total_bytes)
            else {
                return unmeasured(format!(
                    "proxmox reported no memory figures for {}",
                    snapshot.label
                ));
            };
            if total == 0 {
                return unmeasured(format!(
                    "proxmox reported zero total memory for {}",
                    snapshot.label
                ));
            }
            let used_pct = ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
            let avail = total.saturating_sub(used) as f64;
            return Measurement {
                outcome: judge(used_pct, avail, &config),
                latency: None,
                samples: vec![
                    ("used_pct".to_string(), used_pct),
                    ("available_bytes".to_string(), avail),
                ],
            };
        }
        let Some(url) = exporter_url(target) else {
            return not_prepared(NO_EXPORTER_URL);
        };
        let Ok(scrape) = self
            .scraper
            .scrape_recent(
                &target.id,
                &url,
                target.timeout,
                reuse_window(config.interval, DEFAULT_INTERVAL),
            )
            .await
        else {
            return no_scrape();
        };
        let (avail, total) = match platform(&scrape.families)
            .ok_or_else(|| NO_PLATFORM.to_string())
            .and_then(|p| available_and_total(&scrape.families, p))
        {
            Ok(read) => read,
            Err(what) => return missing(&what),
        };
        let used = used_pct(avail, total);
        Measurement {
            outcome: judge(used, avail, &config),
            latency: None,
            samples: vec![
                ("used_pct".to_string(), used),
                ("available_bytes".to_string(), avail),
            ],
        }
    }

    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        let used = facts.samples.iter().find(|(n, _)| n == "used_pct");
        Some(match facts.change {
            AlertChange::Down | AlertChange::Degraded => match used {
                Some((_, value)) => format!("{name}: memory {}% used", pct(*value)),
                None => format!("{name}: memory is running low"),
            },
            AlertChange::Recovered | AlertChange::Improved => {
                format!("{name}: memory is back to normal")
            }
        })
    }

    /// Drop the target's scrape slots.
    fn forget(&self, target: &TargetId) {
        self.scraper.forget(target);
    }
}
