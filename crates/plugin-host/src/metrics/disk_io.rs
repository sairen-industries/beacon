//! The `disk_io` metric: how busy the busiest disk was between two scrapes.
//!
//! Rationale (spec §5): a disk that is busy all the time makes everything
//! on the host slow (queries, logins, deploys) while CPU and memory look
//! fine, so each disk's busy share is judged and the verdict is the
//! busiest one's, with its reason naming the device. Exporters serve disk
//! time as a counter of seconds since boot: node_exporter on Linux counts
//! the seconds each device spent doing I/O, windows_exporter the seconds
//! each volume sat idle. So the busy share is the change in that counter
//! over the seconds between the two scrapes' `at` (BEACON's clock, never
//! the exporter's), clamped to 0–100 since the counters and the clock
//! never tick exactly together. Windows' `_Total` and unlettered
//! `HarddiskVolume*` partitions are left out, as `disk_space` leaves them
//! out. node_exporter already leaves out partitions and loop, ram and zram
//! devices.
//!
//! node_exporter on macOS serves no busy time at all, so the check is
//! Skipped there with that reason: nothing is wrong and nothing can be
//! measured. Only devices present in both scrapes count, so a disk
//! unplugged or plugged in never reads as a reset or a spike. A counter
//! that went backwards (a reboot), a first sample and a failed scrape
//! cannot be judged: all three are Skipped, never Down, and the pair
//! starts again. It is Down only when the operator sets `down_above`.
//!
//! `describe` must name the device, but a Degraded outcome carries no
//! reason, so the last breach's device is kept per target, in memory.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use crate::metrics::common::{
    counter_reset, exporter_url, has_exporter, missing, no_scrape, not_prepared, outcome_only, pct,
    platform, reuse_window, settings, waiting, Platform, NO_EXPORTER_URL, NO_PLATFORM,
};
use crate::metrics::disk_space::is_system_volume;
use crate::metrics::readings::Readings;
use crate::parse::Families;
use crate::scrape::Scraper;

/// How often disk activity is read unless the target says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// Why a macOS scrape has no busy time to judge.
const DARWIN: &str = "node_exporter on macOS does not report disk busy time";

/// Why a node_exporter scrape's disk time cannot be read.
const NODE_MISSING: &str = "the scrape has no node_disk_io_time_seconds_total: \
     enable node_exporter's diskstats collector";

/// Why a windows_exporter scrape's disk time cannot be read.
const WINDOWS_MISSING: &str = "the scrape has no windows_logical_disk_idle_seconds_total: \
     enable windows_exporter's logical_disk collector";

/// Why a scrape with the family still has nothing to judge.
const NONE_LEFT: &str = "no disk to check: every disk in the scrape is excluded or unreadable";

/// Per device or volume: its busy-time counter (Linux io_time seconds) or
/// idle counter (Windows idle seconds), tagged by which.
#[derive(Debug, Clone, PartialEq)]
pub enum DiskTimes {
    Busy(BTreeMap<String, f64>),
    Idle(BTreeMap<String, f64>),
}

/// Why `disk_times` has nothing to judge.
#[derive(Debug, Clone, PartialEq)]
pub enum DiskIoRead {
    /// The exporter cannot report busy time (macOS): Skipped with this reason.
    Skip(String),
    /// The family is absent, or nothing in it can be judged: Unmeasured
    /// with this text.
    Missing(String),
}

/// Err(Skip(reason)) for macOS; Err(Missing(text)) when absent.
///
/// A device whose value is not finite is left out, since it would read as
/// a counter going backwards or a busy share of NaN.
pub fn disk_times(families: &Families, platform: Platform) -> Result<DiskTimes, DiskIoRead> {
    let (family, label, missing_text) = match platform {
        Platform::NodeDarwin => return Err(DiskIoRead::Skip(DARWIN.to_string())),
        Platform::NodeLinux => ("node_disk_io_time_seconds_total", "device", NODE_MISSING),
        Platform::Windows => (
            "windows_logical_disk_idle_seconds_total",
            "volume",
            WINDOWS_MISSING,
        ),
    };
    let samples = families.get(family);
    if samples.is_empty() {
        return Err(DiskIoRead::Missing(missing_text.to_string()));
    }
    let mut read = BTreeMap::new();
    for sample in samples {
        let Some(name) = sample.labels.get(label) else {
            continue;
        };
        if platform == Platform::Windows && is_system_volume(name) {
            continue;
        }
        if sample.value.is_finite() {
            read.entry(name.clone()).or_insert(sample.value);
        }
    }
    if read.is_empty() {
        return Err(DiskIoRead::Missing(NONE_LEFT.to_string()));
    }
    Ok(match platform {
        Platform::Windows => DiskTimes::Idle(read),
        Platform::NodeLinux | Platform::NodeDarwin => DiskTimes::Busy(read),
    })
}

/// Busiest (device, pct) over devices in both readings, from Δcounter / Δseconds;
/// None on a reset or no elapsed time.
///
/// Also None when the two readings share no device, or are of different
/// kinds (the exporter changed between them): there is nothing to judge.
/// Ties go to the first device by name.
pub fn busiest(prev: &DiskTimes, cur: &DiskTimes, elapsed_s: f64) -> Option<(String, f64)> {
    if !(elapsed_s.is_finite() && elapsed_s > 0.0) {
        return None;
    }
    let (prev, cur, idle) = match (prev, cur) {
        (DiskTimes::Busy(p), DiskTimes::Busy(c)) => (p, c, false),
        (DiskTimes::Idle(p), DiskTimes::Idle(c)) => (p, c, true),
        _ => return None,
    };
    let mut best: Option<(String, f64)> = None;
    for (device, now) in cur {
        let Some(before) = prev.get(device) else {
            continue;
        };
        if now < before {
            return None;
        }
        let share = (now - before) / elapsed_s;
        let busy = if idle { 1.0 - share } else { share };
        let busy = (busy * 100.0).clamp(0.0, 100.0);
        if best.as_ref().is_none_or(|(_, top)| busy > *top) {
            best = Some((device.clone(), busy));
        }
    }
    best
}

/// `[target.settings.host.disk_io]`.
///
/// `deny_unknown_fields`: a typo'd `degraded_abve` must fail `prepare`
/// loudly, not leave the operator's limit at its default.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiskIoConfig {
    /// How often to read disk activity; 30s when unset. The scrape it
    /// reads may be up to half this old, so a tick shares the exporter's
    /// scrape.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Degraded at or above this busy %; 90 by default.
    pub degraded_above: u8,
    /// Down at or above this busy %; unset by default.
    pub down_above: Option<u8>,
}

impl Default for DiskIoConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            degraded_above: 90,
            down_above: None,
        }
    }
}

/// `[host.disk_io]` as `prepare` accepts it: each threshold 1–100.
fn config(target: &Target) -> Result<DiskIoConfig, String> {
    let config: DiskIoConfig = settings(target, "disk_io")?;
    let out_of_range = |key: &str| {
        format!("invalid [target.settings.host.disk_io]: {key} must be between 1 and 100")
    };
    if !(1..=100).contains(&config.degraded_above) {
        return Err(out_of_range("degraded_above"));
    }
    if config.down_above.is_some_and(|d| !(1..=100).contains(&d)) {
        return Err(out_of_range("down_above"));
    }
    Ok(config)
}

/// Up, Degraded or Down for `device` at `busy` %, by the operator's thresholds.
fn judge(device: &str, busy: f64, config: &DiskIoConfig) -> Outcome {
    if config.down_above.is_some_and(|d| busy >= f64::from(d)) {
        Outcome::Down {
            reason: DownReason::Check(format!("{device} {}% busy", pct(busy))),
        }
    } else if busy >= f64::from(config.degraded_above) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!("{device} {}% busy", pct(busy))),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Reads disk busy time from the shared scrape.
pub struct DiskIoMetric {
    scraper: Arc<Scraper>,
    readings: Readings<DiskTimes>,
    /// The last breach's busiest device per target, for `describe`.
    devices: Mutex<HashMap<TargetId, String>>,
}

impl DiskIoMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self {
            scraper,
            readings: Readings::new(),
            devices: Mutex::new(HashMap::new()),
        }
    }

    /// The previous reading per target, so tests can supply one taken a
    /// known time ago without waiting.
    /// Tests only, never shipped, as `test_server` is.
    #[cfg(any(test, feature = "test-util"))]
    pub fn readings(&self) -> &Readings<DiskTimes> {
        &self.readings
    }

    /// The devices map; a poisoned lock still holds whole entries, as
    /// each operation is one map call.
    fn devices(&self) -> MutexGuard<'_, HashMap<TargetId, String>> {
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The measurement, and the busiest device when it breaches.
    async fn measure(&self, target: &Target) -> (Measurement, Option<String>) {
        let config = match config(target) {
            Ok(config) => config,
            Err(e) => return (not_prepared(&e), None),
        };
        let Some(url) = exporter_url(target) else {
            return (not_prepared(NO_EXPORTER_URL), None);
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
            self.readings.clear(&target.id);
            return (no_scrape(), None);
        };
        let read = platform(&scrape.families)
            .ok_or_else(|| DiskIoRead::Missing(NO_PLATFORM.to_string()))
            .and_then(|p| disk_times(&scrape.families, p));
        let times = match read {
            Ok(times) => times,
            Err(why) => {
                self.readings.clear(&target.id);
                return match why {
                    DiskIoRead::Skip(reason) => (outcome_only(Outcome::Skipped { reason }), None),
                    DiskIoRead::Missing(text) => (missing(&text), None),
                };
            }
        };
        let Some((prev_at, prev)) =
            self.readings
                .swap(&target.id, url.as_str(), scrape.at, times.clone())
        else {
            return (waiting(), None);
        };
        if prev_at == scrape.at {
            // The same scrape twice (two ticks within its reuse window):
            // still one sample, so no pair to judge yet.
            return (waiting(), None);
        }
        let elapsed_s = (scrape.at - prev_at).as_seconds_f64();
        let Some((device, busy)) = busiest(&prev, &times, elapsed_s) else {
            return (counter_reset(), None);
        };
        let outcome = judge(&device, busy, &config);
        let breach = matches!(outcome, Outcome::Down { .. } | Outcome::Degraded { .. });
        let measurement = Measurement {
            outcome,
            latency: None,
            samples: vec![("busy_pct".to_string(), busy)],
        };
        (measurement, breach.then_some(device))
    }
}

/// By hand, to name the metric without printing its readings.
impl std::fmt::Debug for DiskIoMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskIoMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new("busy_pct", Unit::Percent, "Disk busy")];

#[async_trait]
impl Metric for DiskIoMetric {
    fn id(&self) -> &str {
        "disk_io"
    }

    fn interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A host target whose `[host.exporter]` sets a url: the opt-in.
    fn applies_to(&self, target: &Target) -> bool {
        has_exporter(target)
    }

    /// Only `[host.disk_io]`: the exporter's own `prepare` checks its url.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        config(target).map(|_| ()).map_err(PrepareError)
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let (measurement, device) = self.measure(target).await;
        match device {
            Some(device) => {
                self.devices().insert(target.id.clone(), device);
            }
            None => {
                self.devices().remove(&target.id);
            }
        }
        measurement
    }

    /// `{name}: {device} {pct}% busy`. A Down alert carries its reason; a
    /// Degraded one does not, so the device is the last breach's.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        Some(match facts.change {
            AlertChange::Down | AlertChange::Degraded => {
                if let Some(DownReason::Check(text)) = facts.reason {
                    return Some(format!("{name}: {text}"));
                }
                let busy = facts.samples.iter().find(|(n, _)| n == "busy_pct");
                let device = self.devices().get(&target.id).cloned();
                match (device, busy) {
                    (Some(device), Some((_, busy))) => {
                        format!("{name}: {device} {}% busy", pct(*busy))
                    }
                    (None, Some((_, busy))) => format!("{name}: a disk is {}% busy", pct(*busy)),
                    (Some(device), None) => format!("{name}: {device} is busy"),
                    (None, None) => format!("{name}: a disk is busy"),
                }
            }
            AlertChange::Recovered | AlertChange::Improved => {
                format!("{name}: disk activity is back to normal")
            }
        })
    }

    /// Drop the target's reading, its scrape slots and its last device.
    fn forget(&self, target: &TargetId) {
        self.readings.forget(target);
        self.scraper.forget(target);
        self.devices().remove(target);
    }
}
