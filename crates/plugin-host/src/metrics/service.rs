//! The `service` metric: whether the services the operator names are running.
//!
//! Rationale (spec §5): a host can answer pings, keep its disks and memory
//! healthy, and still be down to its users because the one service they
//! need crashed. Both exporters already serve every service's state:
//! node_exporter's systemd collector (`--collector.systemd`) as
//! `node_systemd_unit_state`, and windows_exporter's service collector as
//! `windows_service_state`. Each has one series per state per service,
//! and the series whose value is 1 names the current state. So the check
//! reads the names the operator lists and nothing else: which services
//! matter is theirs to say.
//!
//! Names are matched the way operators write them: on systemd, `nginx`
//! means `nginx.service` (unit names are case-sensitive, so only the
//! suffix is added), and Windows service names compare without regard to
//! case, as Windows itself compares them. A running service is Up, one
//! starting or stopping is Degraded, and a stopped, failed or unlisted one
//! is Down, since that is the outage the check exists to catch. A state
//! the check does not know, or a unit with no state set, is Degraded: it
//! is not running, but it cannot honestly be called stopped either. The
//! reason names every service not running, in the order the operator
//! wrote them.
//!
//! A scrape without the family is Unmeasured, saying how to enable it; a
//! failed scrape is Skipped, since `exporter` reports that outage. The
//! check applies once the exporter is named and `names` lists at least
//! one service. A `[host.service]` table that does not parse applies too,
//! so `prepare` refuses it loudly rather than the check silently not run.
//!
//! `describe` must name the services, but a Degraded outcome carries no
//! reason, so the last breach's reason is kept per target, in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use crate::metrics::common::{
    exporter_url, has_exporter, missing, no_scrape, not_prepared, platform, reuse_window, settings,
    unmeasured, Platform, NO_EXPORTER_URL, NO_PLATFORM,
};
use crate::parse::Families;
use crate::scrape::Scraper;

/// How often services are read unless the target says otherwise.
pub(crate) const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// node_exporter's systemd family.
const SYSTEMD: &str = "node_systemd_unit_state";

/// windows_exporter's service family.
const WINDOWS: &str = "windows_service_state";

/// Why a Linux scrape has no service states.
const LINUX_MISSING: &str =
    "node_exporter has no systemd collector: start it with --collector.systemd";

/// Why a macOS scrape has no service states: node_exporter has no
/// collector for launchd.
const DARWIN_MISSING: &str = "node_exporter on macOS has no service states";

/// Why a Windows scrape has no service states.
const WINDOWS_MISSING: &str =
    "no windows_service_state in the scrape: enable windows_exporter's service collector";

/// The state text of a named service the exporter does not list.
const NOT_LISTED: &str = "not listed";

/// The state text of a listed service with no state series at 1.
const UNKNOWN: &str = "unknown";

/// How a named service stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceHealth {
    /// systemd `active`, Windows `running`: Up.
    Running,
    /// Starting, stopping, or a state the check does not know: Degraded.
    Changing,
    /// systemd `inactive`/`failed`, Windows `stopped`/`paused`: Down.
    Stopped,
    /// The exporter lists no such service: Down.
    Unlisted,
}

/// A systemd state's health.
fn systemd_health(state: &str) -> ServiceHealth {
    match state {
        "active" => ServiceHealth::Running,
        "inactive" | "failed" => ServiceHealth::Stopped,
        // `activating`, `deactivating`, and anything newer.
        _ => ServiceHealth::Changing,
    }
}

/// A Windows state's health.
fn windows_health(state: &str) -> ServiceHealth {
    match state {
        "running" => ServiceHealth::Running,
        "stopped" | "paused" => ServiceHealth::Stopped,
        // Every `… pending` state, and `unknown`.
        _ => ServiceHealth::Changing,
    }
}

/// How one exporter serves service states.
#[derive(Clone, Copy)]
struct Reader {
    /// The family holding one series per state per service.
    family: &'static str,
    /// Why a scrape without that family cannot be read.
    missing: &'static str,
    /// A state's health.
    health: fn(&str) -> ServiceHealth,
    /// Whether the operator's name (first) is the listed one (second).
    matches: fn(&str, &str) -> bool,
}

const SYSTEMD_READER: Reader = Reader {
    family: SYSTEMD,
    missing: LINUX_MISSING,
    health: systemd_health,
    matches: systemd_matches,
};

const WINDOWS_READER: Reader = Reader {
    family: WINDOWS,
    missing: WINDOWS_MISSING,
    health: windows_health,
    matches: windows_matches,
};

/// Each configured name with its current state text and health; Err is the
/// `missing` text (no systemd / service family).
///
/// A listed service is named as the exporter spells it (`nginx.service`,
/// `postgresql`); an unlisted one as the operator wrote it, with the state
/// text `not listed`.
pub fn states(
    families: &Families,
    platform: Platform,
    names: &[String],
) -> Result<Vec<(String, String, ServiceHealth)>, String> {
    let reader = match platform {
        Platform::NodeLinux => SYSTEMD_READER,
        Platform::NodeDarwin => return Err(DARWIN_MISSING.to_string()),
        Platform::Windows => WINDOWS_READER,
    };
    let Reader {
        family,
        missing,
        health,
        matches,
    } = reader;
    let series = families.get(family);
    if series.is_empty() {
        return Err(missing.to_string());
    }
    Ok(names
        .iter()
        .map(|wanted| {
            let mine: Vec<_> = series
                .iter()
                .filter(|s| s.labels.get("name").is_some_and(|n| matches(wanted, n)))
                .collect();
            let Some(first) = mine.first() else {
                return (
                    wanted.clone(),
                    NOT_LISTED.to_string(),
                    ServiceHealth::Unlisted,
                );
            };
            let listed = first.labels.get("name").cloned().unwrap_or_default();
            match mine
                .iter()
                .find(|s| s.value == 1.0)
                .and_then(|s| s.labels.get("state"))
            {
                Some(state) => (listed, state.clone(), health(state)),
                None => (listed, UNKNOWN.to_string(), ServiceHealth::Changing),
            }
        })
        .collect())
}

/// systemd: a name without a `.` is that name's `.service` unit.
fn systemd_matches(wanted: &str, listed: &str) -> bool {
    if wanted.contains('.') {
        listed == wanted
    } else {
        listed
            .strip_suffix(".service")
            .is_some_and(|stem| stem == wanted)
    }
}

/// Windows: names compare without regard to case.
fn windows_matches(wanted: &str, listed: &str) -> bool {
    wanted.to_lowercase() == listed.to_lowercase()
}

/// Split, trim and drop empties.
pub fn parse_names(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// `[target.settings.host.service]`.
///
/// `deny_unknown_fields`: a typo'd `name` must fail `prepare` loudly, not
/// leave the check with no services to read.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServiceConfig {
    /// Comma-separated service names; the check's opt-in.
    pub names: Option<String>,
    /// How often to read the services; 30s when unset. The scrape it
    /// reads may be up to half this old, so a tick shares the exporter's.
    #[serde(with = "humantime_serde::option")]
    pub interval: Option<Duration>,
}

impl ServiceConfig {
    fn names(&self) -> Vec<String> {
        parse_names(self.names.as_deref().unwrap_or_default())
    }
}

/// `[host.service]` as `prepare` accepts it.
fn config(target: &Target) -> Result<ServiceConfig, String> {
    settings(target, "service")
}

/// Up, Degraded or Down for `read`, with the reason naming every service
/// not running, for a Down or a Degraded one alike.
fn judge(read: &[(String, String, ServiceHealth)]) -> (Outcome, Option<String>) {
    let not_running: Vec<String> = read
        .iter()
        .filter(|(_, _, h)| *h != ServiceHealth::Running)
        .map(|(name, state, health)| match health {
            ServiceHealth::Unlisted => format!("{name} is not listed by the exporter"),
            _ => format!("{name} is {state}"),
        })
        .collect();
    if not_running.is_empty() {
        return (Outcome::Up { status: 0 }, None);
    }
    let reason = not_running.join("; ");
    let down = read
        .iter()
        .any(|(_, _, h)| matches!(h, ServiceHealth::Stopped | ServiceHealth::Unlisted));
    let outcome = if down {
        Outcome::Down {
            reason: DownReason::Check(reason.clone()),
        }
    } else {
        Outcome::Degraded {
            status: 0,
            reason: Some(reason.clone()),
        }
    };
    (outcome, Some(reason))
}

/// Reads service states from the shared scrape.
pub struct ServiceMetric {
    scraper: Arc<Scraper>,
    /// The last breach's reason per target, for `describe`.
    reasons: Mutex<HashMap<TargetId, String>>,
}

impl ServiceMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self {
            scraper,
            reasons: Mutex::new(HashMap::new()),
        }
    }

    /// The reasons map; a poisoned lock still holds whole entries, as
    /// each operation is one map call.
    fn reasons(&self) -> MutexGuard<'_, HashMap<TargetId, String>> {
        self.reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The measurement, and its reason when it breaches.
    async fn measure(&self, target: &Target) -> (Measurement, Option<String>) {
        let config = match config(target) {
            Ok(config) => config,
            Err(e) => return (not_prepared(&e), None),
        };
        let names = config.names();
        if names.is_empty() {
            return (
                unmeasured(
                    "no [target.settings.host.service] names; \
                     applies_to() should have excluded this target"
                        .to_string(),
                ),
                None,
            );
        }
        let Some(url) = exporter_url(target) else {
            return (not_prepared(NO_EXPORTER_URL), None);
        };
        let window = reuse_window(
            config.interval.unwrap_or(DEFAULT_INTERVAL),
            DEFAULT_INTERVAL,
        );
        let Ok(scrape) = self
            .scraper
            .scrape_recent(&target.id, &url, target.timeout, window)
            .await
        else {
            return (no_scrape(), None);
        };
        let read = match platform(&scrape.families)
            .ok_or_else(|| NO_PLATFORM.to_string())
            .and_then(|p| states(&scrape.families, p, &names))
        {
            Ok(read) => read,
            Err(what) => return (missing(&what), None),
        };
        let running = read
            .iter()
            .filter(|(_, _, h)| *h == ServiceHealth::Running)
            .count();
        let (outcome, reason) = judge(&read);
        let measurement = Measurement {
            outcome,
            latency: None,
            samples: vec![
                ("running".to_string(), running as f64),
                ("expected".to_string(), read.len() as f64),
            ],
        };
        (measurement, reason)
    }
}

/// By hand, to name the metric without printing its scraper.
impl std::fmt::Debug for ServiceMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceMetric").finish_non_exhaustive()
    }
}

/// The alert's (running, expected) samples, when it carries both.
fn counts(facts: &AlertFacts<'_>) -> Option<(f64, f64)> {
    let get = |key: &str| {
        facts
            .samples
            .iter()
            .find(|(n, _)| n == key)
            .map(|(_, v)| *v)
    };
    Some((get("running")?, get("expected")?))
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("running", Unit::Count, "Running"),
    Sample::new("expected", Unit::Count, "Expected"),
];

#[async_trait]
impl Metric for ServiceMetric {
    fn id(&self) -> &str {
        "service"
    }

    /// Whether the expected services run at all: a Down here is a service being gone.
    fn is_availability(&self) -> bool {
        true
    }

    fn interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A host target whose exporter is named and whose `[host.service]`
    /// lists a name, or does not parse (so `prepare` refuses it).
    fn applies_to(&self, target: &Target) -> bool {
        has_exporter(target)
            && match config(target) {
                Ok(config) => !config.names().is_empty(),
                Err(_) => true,
            }
    }

    /// Only `[host.service]`: the exporter's own `prepare` checks its url.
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

    /// `{name}: {reason}`. A Down alert carries its reason; a Degraded one
    /// does not, so it is the last breach's. A recovery from Down to
    /// Degraded is not "every service running", so it gives the count.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        Some(match facts.change {
            AlertChange::Down | AlertChange::Degraded => {
                if let Some(DownReason::Check(text)) = facts.reason {
                    return Some(format!("{name}: {text}"));
                }
                if let Some(reason) = self.reasons().get(&target.id) {
                    return Some(format!("{name}: {reason}"));
                }
                match counts(facts) {
                    Some((running, expected)) => {
                        format!("{name}: {running} of {expected} services running")
                    }
                    None => format!("{name}: a service is not running"),
                }
            }
            AlertChange::Recovered | AlertChange::Improved => match counts(facts) {
                Some((running, expected)) if running < expected => {
                    format!("{name}: {running} of {expected} services running")
                }
                _ => format!("{name}: every service is running again"),
            },
        })
    }

    /// Drop the target's scrape slots and its last reason.
    fn forget(&self, target: &TargetId) {
        self.scraper.forget(target);
        self.reasons().remove(target);
    }
}
