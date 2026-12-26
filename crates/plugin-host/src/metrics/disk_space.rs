//! The `disk_space` metric: how full each disk is, and when it will fill.
//!
//! Rationale (spec §5): a full disk takes a server down in ways that look
//! like anything else (a database that stops writing, logs that stop, a
//! deploy that fails), so each real disk is judged on its own and the
//! verdict is the worst one's, with its reason naming the mount. What is
//! not a real disk is left out: node_exporter reports in-memory and
//! virtual filesystems (tmpfs, overlay, snaps) and read-only mounts that
//! can never fill, and windows_exporter reports a `_Total` and unlettered
//! `HarddiskVolume*` system partitions. A mount whose numbers cannot be
//! judged (NaN, a size of 0, more available than its size, as quota
//! filesystems report) is left out too, never read as 0% or 100% full.
//!
//! The forecast (`forecast.rs`) turns a disk filling fast into Degraded
//! before it crosses a percentage, and names when it fills. A mount the
//! operator names in `mounts` that is not in the scrape at all is Down:
//! it was unmounted, or the name is wrong, and either way nothing checks
//! it. One that is in the scrape but left out is not "missing", so it is
//! left out like any other; with nothing left to judge, the check is
//! Unmeasured. A failed scrape is Skipped: `exporter` reports that outage.
//!
//! `describe` must name the mount, but a Degraded outcome carries no
//! reason, so the last judged reason is kept per target, in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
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
use crate::metrics::forecast::History;
use crate::parse::Families;
use crate::scrape::Scraper;

/// How often disk space is read unless the target says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// Why a node_exporter scrape's disks cannot be read.
const NODE_MISSING: &str =
    "the scrape has no node_filesystem_size_bytes or node_filesystem_avail_bytes";

/// Why a windows_exporter scrape's disks cannot be read.
const WINDOWS_MISSING: &str = "the scrape has no windows_logical_disk_size_bytes or \
     windows_logical_disk_free_bytes: enable windows_exporter's logical_disk collector";

/// Why a scrape with disk families still has nothing to judge.
const NONE_LEFT: &str =
    "no disk to check: every filesystem in the scrape is excluded or unreadable";

/// node_exporter filesystems that are not disks: in memory, or virtual.
const EXCLUDED_FSTYPES: [&str; 6] = ["tmpfs", "ramfs", "overlay", "squashfs", "nsfs", "devtmpfs"];

/// One disk: its mount point or volume, size and bytes available.
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub name: String,
    pub size: f64,
    pub avail: f64,
}

/// Mounts after the spec's exclusions and the `mounts` filter; Err is the
/// `missing` text.
///
/// With no filter, a scrape whose every disk is left out is an Err: there
/// is nothing to judge. With a filter, the list may be empty, and the
/// probe reports each named mount that is absent.
pub fn mounts(
    families: &Families,
    platform: Platform,
    only: &[String],
) -> Result<Vec<Mount>, String> {
    let all = match platform {
        Platform::NodeLinux | Platform::NodeDarwin => node(families)?,
        Platform::Windows => windows(families)?,
    };
    if only.is_empty() {
        if all.is_empty() {
            return Err(NONE_LEFT.to_string());
        }
        return Ok(all);
    }
    Ok(all
        .into_iter()
        .filter(|m| only.iter().any(|o| same(platform, o, &m.name)))
        .collect())
}

/// A windows_exporter volume that is not a disk to judge: the `_Total`
/// sum, or an unlettered `HarddiskVolume*` system partition. `disk_io`
/// leaves out the same volumes.
pub fn is_system_volume(volume: &str) -> bool {
    volume == "_Total" || volume.starts_with("HarddiskVolume")
}

/// A size and an available figure that can be judged.
fn usable(size: f64, avail: f64) -> bool {
    size.is_finite() && avail.is_finite() && size > 0.0 && (0.0..=size).contains(&avail)
}

/// Adds `mount` unless one of that name is already listed (a bind mount
/// of the same point on another device): the first wins.
fn push(out: &mut Vec<Mount>, mount: Mount) {
    if !out.iter().any(|m| m.name == mount.name) {
        out.push(mount);
    }
}

fn node(families: &Families) -> Result<Vec<Mount>, String> {
    let sizes = families.get("node_filesystem_size_bytes");
    let avails = families.get("node_filesystem_avail_bytes");
    if sizes.is_empty() || avails.is_empty() {
        return Err(NODE_MISSING.to_string());
    }
    let readonly = families.get("node_filesystem_readonly");
    let mut out = Vec::new();
    for size in sizes {
        let Some(name) = size.labels.get("mountpoint") else {
            continue;
        };
        if size
            .labels
            .get("fstype")
            .is_some_and(|f| EXCLUDED_FSTYPES.contains(&f.as_str()))
        {
            continue;
        }
        // The same series labels in every family: one filesystem.
        if readonly
            .iter()
            .any(|r| r.labels == size.labels && r.value == 1.0)
        {
            continue;
        }
        let Some(avail) = avails.iter().find(|a| a.labels == size.labels) else {
            continue;
        };
        if usable(size.value, avail.value) {
            push(
                &mut out,
                Mount {
                    name: name.clone(),
                    size: size.value,
                    avail: avail.value,
                },
            );
        }
    }
    Ok(out)
}

fn windows(families: &Families) -> Result<Vec<Mount>, String> {
    let sizes = families.get("windows_logical_disk_size_bytes");
    let frees = families.get("windows_logical_disk_free_bytes");
    if sizes.is_empty() || frees.is_empty() {
        return Err(WINDOWS_MISSING.to_string());
    }
    let mut out = Vec::new();
    for size in sizes {
        let Some(volume) = size.labels.get("volume") else {
            continue;
        };
        if is_system_volume(volume) {
            continue;
        }
        let Some(free) = frees
            .iter()
            .find(|f| f.labels.get("volume") == Some(volume))
        else {
            continue;
        };
        if usable(size.value, free.value) {
            push(
                &mut out,
                Mount {
                    name: volume.clone(),
                    size: size.value,
                    avail: free.value,
                },
            );
        }
    }
    Ok(out)
}

/// Every mount or volume the scrape names, left out or not.
fn listed(families: &Families, platform: Platform) -> Vec<String> {
    let (families_named, label) = match platform {
        Platform::NodeLinux | Platform::NodeDarwin => (
            ["node_filesystem_size_bytes", "node_filesystem_avail_bytes"],
            "mountpoint",
        ),
        Platform::Windows => (
            [
                "windows_logical_disk_size_bytes",
                "windows_logical_disk_free_bytes",
            ],
            "volume",
        ),
    };
    families_named
        .iter()
        .flat_map(|f| families.get(f))
        .filter_map(|s| s.labels.get(label).cloned())
        .collect()
}

/// Whether the operator's `wanted` names the mount `name`. Windows drive
/// letters match in either case, as Windows itself does.
fn same(platform: Platform, wanted: &str, name: &str) -> bool {
    match platform {
        Platform::Windows => wanted.eq_ignore_ascii_case(name),
        Platform::NodeLinux | Platform::NodeDarwin => wanted == name,
    }
}

/// The `mounts` setting as a list: split on commas and trimmed, empty
/// entries and repeats dropped.
fn wanted(config: &DiskSpaceConfig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in config.mounts.as_deref().unwrap_or("").split(',') {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|o| o == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// `[target.settings.host.disk_space]`.
///
/// `deny_unknown_fields`: a typo'd `mount` must fail `prepare` loudly,
/// not leave every disk checked when the operator meant one.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiskSpaceConfig {
    /// How often to read disk space; 30s when unset. The scrape it reads
    /// may be up to half this old, so a tick shares the exporter's scrape.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Degraded at or above this % full on any mount; 85 by default.
    pub degraded_above: u8,
    /// Down at or above this % full on any mount; 95 by default.
    pub down_above: u8,
    /// Degraded when a mount is forecast to fill within this; 24h by
    /// default, and zero turns the forecast off.
    #[serde(with = "humantime_serde")]
    pub fill_warning: Duration,
    /// Comma-separated mounts or volumes to check; every disk when unset.
    pub mounts: Option<String>,
}

impl Default for DiskSpaceConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            degraded_above: 85,
            down_above: 95,
            fill_warning: Duration::from_secs(24 * 60 * 60),
            mounts: None,
        }
    }
}

/// `[host.disk_space]` as `prepare` accepts it: each threshold 1–100.
fn config(target: &Target) -> Result<DiskSpaceConfig, String> {
    let config: DiskSpaceConfig = settings(target, "disk_space")?;
    for (key, value) in [
        ("degraded_above", config.degraded_above),
        ("down_above", config.down_above),
    ] {
        if !(1..=100).contains(&value) {
            return Err(format!(
                "invalid [target.settings.host.disk_space]: {key} must be between 1 and 100"
            ));
        }
    }
    Ok(config)
}

/// How bad one mount is. Ordered, so the worst is the greatest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Fine,
    Degraded,
    Down,
}

/// One mount's breach: how bad, when it fills and how full (for
/// ordering), and its words.
struct Breach {
    level: Level,
    /// The forecast when it is inside `fill_warning`; None otherwise.
    hours: Option<f64>,
    used: f64,
    text: String,
}

/// Used % of a mount; its avail is within 0..=size, so this is 0–100.
fn used_pct(mount: &Mount) -> f64 {
    ((1.0 - mount.avail / mount.size) * 100.0).clamp(0.0, 100.0)
}

/// Hours as a duration rounded to minutes ("1h 40m"), at least a minute.
fn fill_in(hours: f64) -> String {
    let minutes = (hours * 60.0).round().clamp(1.0, 1e9);
    humantime::format_duration(Duration::from_secs(minutes as u64 * 60)).to_string()
}

/// Orders forecasts soonest first, with no forecast after any.
fn fills_sooner(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The verdict over judged mounts (each with its forecast, if any) and
/// named mounts absent from the scrape, with the reason for a breach.
fn judge(
    judged: &[(Mount, Option<f64>)],
    absent: &[String],
    config: &DiskSpaceConfig,
) -> (Outcome, Option<String>) {
    let warn_hours = config.fill_warning.as_secs_f64() / 3600.0;
    let mut breaches: Vec<Breach> = absent
        .iter()
        .map(|name| Breach {
            level: Level::Down,
            hours: None,
            used: f64::INFINITY,
            text: format!("{name} is not in the scrape"),
        })
        .collect();
    for (mount, hours) in judged {
        let used = used_pct(mount);
        let by_pct = if used >= f64::from(config.down_above) {
            Level::Down
        } else if used >= f64::from(config.degraded_above) {
            Level::Degraded
        } else {
            Level::Fine
        };
        let soon = hours.filter(|h| warn_hours > 0.0 && *h < warn_hours);
        let by_forecast = if soon.is_some() {
            Level::Degraded
        } else {
            Level::Fine
        };
        let name = &mount.name;
        let breach = if by_pct >= by_forecast && by_pct > Level::Fine {
            Some((by_pct, format!("{name} is {}% full", pct(used))))
        } else if by_forecast > Level::Fine {
            hours.map(|h| (by_forecast, format!("{name} will fill in {}", fill_in(h))))
        } else {
            None
        };
        if let Some((level, text)) = breach {
            breaches.push(Breach {
                level,
                hours: soon,
                used,
                text,
            });
        }
    }
    // Worst first; among equals, the soonest to fill (a mount with no
    // forecast inside fill_warning last), then the fuller. Stable, so
    // absent mounts keep the operator's order.
    breaches.sort_by(|a, b| {
        b.level
            .cmp(&a.level)
            .then(fills_sooner(a.hours, b.hours))
            .then(b.used.total_cmp(&a.used))
    });
    let Some(worst) = breaches.first().map(|b| b.level) else {
        return (Outcome::Up { status: 0 }, None);
    };
    let reason = breaches
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let outcome = match worst {
        Level::Down => Outcome::Down {
            reason: DownReason::Check(reason.clone()),
        },
        Level::Degraded => Outcome::Degraded {
            status: 0,
            reason: Some(reason.clone()),
        },
        Level::Fine => Outcome::Up { status: 0 },
    };
    (outcome, Some(reason))
}

/// The fullest judged mount's used % and free bytes, then the soonest
/// forecast when any mount has one.
fn samples(judged: &[(Mount, Option<f64>)]) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    let fullest = judged
        .iter()
        .map(|(m, _)| (used_pct(m), m.avail))
        .reduce(|a, b| if b.0 > a.0 { b } else { a });
    if let Some((used, free)) = fullest {
        out.push(("used_pct".to_string(), used));
        out.push(("free_bytes".to_string(), free));
    }
    let soonest = judged.iter().filter_map(|(_, h)| *h).reduce(f64::min);
    if let Some(hours) = soonest {
        out.push(("hours_to_full".to_string(), hours));
    }
    out
}

/// Reads disk space from the shared scrape and forecasts when it fills.
pub struct DiskSpaceMetric {
    scraper: Arc<Scraper>,
    history: History,
    /// The last breach's reason per target, for `describe`.
    reasons: Mutex<HashMap<TargetId, String>>,
    proxmox: Option<Arc<dyn ProxmoxTelemetry>>,
}

impl DiskSpaceMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self::with_proxmox(scraper, None)
    }

    pub fn with_proxmox(scraper: Arc<Scraper>, proxmox: Option<Arc<dyn ProxmoxTelemetry>>) -> Self {
        Self {
            scraper,
            history: History::new(),
            reasons: Mutex::new(HashMap::new()),
            proxmox,
        }
    }

    /// The forecast's free-space points, so tests can supply an hour of
    /// them without waiting one.
    /// Tests only, never shipped, as `test_server` is.
    #[cfg(any(test, feature = "test-util"))]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The reasons map; a poisoned lock still holds whole entries, as
    /// each operation is one map call.
    fn reasons(&self) -> MutexGuard<'_, HashMap<TargetId, String>> {
        self.reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Proxmox-backed disk space for a target with no exporter URL.
    async fn measure_proxmox(
        &self,
        target: &Target,
        config: &DiskSpaceConfig,
    ) -> (Measurement, Option<String>) {
        let Some(proxmox) = &self.proxmox else {
            return (not_prepared(NO_EXPORTER_URL), None);
        };
        let Some(pt) = proxmox_target(target) else {
            return (not_prepared(NO_EXPORTER_URL), None);
        };
        let snapshot = match read_proxmox(proxmox, target).await {
            Ok(snapshot) => snapshot,
            Err(msg) => return (unmeasured(msg), None),
        };
        if !snapshot.running {
            return (skipped("guest is stopped"), None);
        }
        if let Some(reason) = snapshot.disk_unavailable {
            return (skipped(&reason), None);
        }
        let Some(total) = snapshot.disk_total_bytes.filter(|&t| t > 0) else {
            return (
                skipped("proxmox reported no disk size for this guest"),
                None,
            );
        };
        let Some(used) = snapshot.disk_used_bytes else {
            return (
                unmeasured(format!(
                    "proxmox reported no disk usage for {}",
                    snapshot.label
                )),
                None,
            );
        };
        let mount = Mount {
            name: snapshot.label.clone(),
            size: total as f64,
            avail: total.saturating_sub(used.min(total)) as f64,
        };
        let forecast_on = !config.fill_warning.is_zero();
        let source = pt.source_key();
        let hours = if forecast_on {
            self.history
                .add(&target.id, &source, &mount.name, snapshot.at, mount.avail);
            self.history
                .hours_to_full(&target.id, &mount.name)
                .filter(|h| h.is_finite())
        } else {
            None
        };
        let judged = vec![(mount, hours)];
        let (outcome, reason) = judge(&judged, &[], config);
        (
            Measurement {
                outcome,
                latency: None,
                samples: samples(&judged),
            },
            reason,
        )
    }

    /// The measurement, and the breach reason when there is one.
    async fn measure(&self, target: &Target) -> (Measurement, Option<String>) {
        let config = match config(target) {
            Ok(config) => config,
            Err(e) => return (not_prepared(&e), None),
        };
        if !has_exporter(target) {
            return self.measure_proxmox(target, &config).await;
        }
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
            return (no_scrape(), None);
        };
        let only = wanted(&config);
        let read = platform(&scrape.families)
            .ok_or_else(|| NO_PLATFORM.to_string())
            .and_then(|p| Ok((p, mounts(&scrape.families, p, &only)?)));
        let (platform, found) = match read {
            Ok(read) => read,
            Err(what) => return (missing(&what), None),
        };
        let listed = listed(&scrape.families, platform);
        let absent: Vec<String> = only
            .iter()
            .filter(|w| !listed.iter().any(|n| same(platform, w, n)))
            .cloned()
            .collect();
        if found.is_empty() && absent.is_empty() {
            return (missing(NONE_LEFT), None);
        }

        let forecast_on = !config.fill_warning.is_zero();
        let judged: Vec<(Mount, Option<f64>)> = found
            .into_iter()
            .map(|m| {
                let hours = if forecast_on {
                    self.history
                        .add(&target.id, url.as_str(), &m.name, scrape.at, m.avail);
                    self.history
                        .hours_to_full(&target.id, &m.name)
                        .filter(|h| h.is_finite())
                } else {
                    None
                };
                (m, hours)
            })
            .collect();
        let (outcome, reason) = judge(&judged, &absent, &config);
        let measurement = Measurement {
            outcome,
            latency: None,
            samples: samples(&judged),
        };
        (measurement, reason)
    }
}

/// By hand, to name the metric without printing its state.
impl std::fmt::Debug for DiskSpaceMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskSpaceMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("used_pct", Unit::Percent, "Disk used"),
    Sample::new("free_bytes", Unit::Bytes, "Disk free"),
    Sample::new("hours_to_full", Unit::Hours, "Full in"),
];

#[async_trait]
impl Metric for DiskSpaceMetric {
    fn id(&self) -> &str {
        "disk_space"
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

    /// Only `[host.disk_space]`: the exporter's own `prepare` checks its url.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        config(target).map(|_| ()).map_err(PrepareError)
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let (measurement, reason) = self.measure(target).await;
        match reason {
            Some(reason) => {
                self.reasons().insert(target.id.clone(), reason);
            }
            None => {
                self.reasons().remove(&target.id);
            }
        }
        measurement
    }

    /// `{name}: {reason}`, naming the mount. A Down alert carries its
    /// reason; a Degraded one does not, so it is the last probe's.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        Some(match facts.change {
            AlertChange::Down | AlertChange::Degraded => {
                let reason = match facts.reason {
                    Some(DownReason::Check(text)) => Some(text.clone()),
                    _ => self.reasons().get(&target.id).cloned(),
                };
                let used = facts.samples.iter().find(|(n, _)| n == "used_pct");
                match (reason, used) {
                    (Some(reason), _) => format!("{name}: {reason}"),
                    (None, Some((_, used))) => format!("{name}: a disk is {}% full", pct(*used)),
                    (None, None) => format!("{name}: a disk is running out of space"),
                }
            }
            AlertChange::Recovered | AlertChange::Improved => {
                format!("{name}: disk space is back to normal")
            }
        })
    }

    /// Drop the target's scrape slots, forecast history and last reason.
    fn forget(&self, target: &TargetId) {
        self.scraper.forget(target);
        self.history.forget(target);
        self.reasons().remove(target);
    }
}
