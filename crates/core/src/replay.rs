//! Replay recorded history through an analyst offline, and measure it.
//!
//! Rationale (row 3.3): an analyst is measured against real history before
//! anyone trusts it, instead of being argued about. Replay reports how often
//! it raises episodes, how many of them a real incident explains, and how
//! many injected synthetic faults it catches, and how fast.
//!
//! - **Read-only.** The database is opened with SQLite `mode=ro` and never
//!   migrated, so it is safe to point at the file a running daemon holds
//!   open in WAL mode. A database of any other schema version is refused
//!   rather than migrated or misread: migrating would write to the
//!   operator's live history, and misreading would measure nonsense.
//! - **The same path as live.** Each target's probes are fed, in recorded
//!   time order across every metric, through the real `SampleBus`, into
//!   fresh analysts from the same `Plugin::intelligence()` the daemon uses
//!   (no checkpoint is restored). As in `AnalystRunner::feed`, a probe's
//!   samples all reach the bus and the probe's last emission is observed,
//!   once per probe. Signals fold into episodes through the same
//!   `episode::extend_or_open`, with each probe's recorded time as `now`.
//!   So replay and live cannot disagree about what the analyst saw or what
//!   an episode is. `observe` is called directly, with no timeout, because
//!   replay is offline.
//! - **Applicability is judged from the recorded sample names.** The
//!   database stores no target URLs, so `Metric::applies_to` cannot be
//!   asked. `missing_inputs` against the names the analyst's own plugin
//!   actually recorded for a target is the same rule the live wiring
//!   applies, applied to what happened.
//! - **Explained.** An episode is explained when any probe of its target,
//!   on any metric, recorded `down` or `degraded` within `EXPLAIN_WINDOW`
//!   (±30 min) of it. BEACON stores no verdict history, so a stored probe
//!   outcome is the closest evidence of an incident; it is slightly more
//!   lenient than a verdict change. `unmeasured` and `skipped` are BEACON's
//!   own or another metric's business and never explain anything. The
//!   unexplained episodes are the false-positive candidates.
//! - **Outages are excluded as live** (slice 20). Each pass keeps one
//!   `ExclusionWindow` for the target, fed every probe in recorded order
//!   with whether its metric is an availability metric (from the same
//!   `build_registry` the daemon probes from). An excluded probe reaches
//!   neither the bus nor the analyst, and the first probe after a window
//!   resets the bus first, as `AnalystHost` does. `exclusion: false`
//!   replays every probe, as before the slice. The windows depend only on
//!   stored outcomes, so history from before the slice is excluded too.
//! - **Recoveries** measure the settling period. At each probe after which
//!   no availability metric of the target is failing, each availability
//!   metric's samples get a `Recovery`: how long until three consecutive
//!   probes of that metric are back at or below the p90 of its last 50
//!   learned values. Fewer than 10 learned values, or no return before the
//!   target's next window opens or history ends, is `None`.
//! - **Episodes by cause** (slice 20). Each episode is counted under the
//!   cause of the nearest incident of its target that the cause verifier
//!   finished diagnosing, within `EXPLAIN_WINDOW` of the episode, or under
//!   `"uncategorised"`. The `diagnoses` table is read with plain SQL, as
//!   every other table here is, never through `Store`, and only when it
//!   exists. A pending row has no verdict and names no cause. History from
//!   before the verifier has no diagnosis, so it is uncategorised: replay
//!   never infers a cause from probe outcomes. Every episode is counted,
//!   explained or not, so the split also shows which explained episodes
//!   sat beside a planned stop rather than a fault.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::bus::SampleBus;
use crate::cause::CAUSE_VERIFIER_ID;
use crate::diagnosis::Cause;
use crate::domain::{AnalystStatus, Outcome, TargetId};
use crate::episode::{extend_or_open, Episode, EpisodeWrite};
use crate::exclusion::{Admit, ExclusionWindow, SETTLE};
use crate::plugin::{build_registry, missing_inputs, Analyst, Plugin};
use crate::store::migrate;

/// How close a down or degraded probe must be to an episode to explain it.
pub const EXPLAIN_WINDOW: Duration = Duration::from_secs(30 * 60);

/// The `by_cause` key of an episode no diagnosed incident is near.
pub const UNCATEGORISED: &str = "uncategorised";

/// How many learned values before a window define a sample's normal.
pub const RECOVERY_BASELINE: usize = 50;

/// The fewest learned values a recovery is measured against.
pub const RECOVERY_MIN_BASELINE: usize = 10;

/// How many consecutive probes at or below normal count as back to normal.
pub const RECOVERY_RUN: usize = 3;

/// How many synthetic faults an injection run adds.
pub const INJECTED_FAULTS: usize = 5;

/// A synthetic fault applied to one sample.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub enum Fault {
    /// Multiply the sample by `factor` for `duration`.
    Step { factor: f64, duration: Duration },
    /// Ramp the multiplier from 1 to `factor` over `ramp`, then hold
    /// `factor` for `hold`.
    Drift {
        factor: f64,
        ramp: Duration,
        hold: Duration,
    },
}

impl Fault {
    /// How long one fault lasts, start to end.
    fn total(&self) -> Duration {
        match self {
            Fault::Step { duration, .. } => *duration,
            Fault::Drift { ramp, hold, .. } => ramp.saturating_add(*hold),
        }
    }

    /// The multiplier `elapsed` into the fault.
    fn multiplier(&self, elapsed: Duration) -> f64 {
        match self {
            Fault::Step { factor, .. } => *factor,
            Fault::Drift { factor, ramp, .. } => {
                if elapsed < *ramp {
                    1.0 + (factor - 1.0) * (elapsed.as_secs_f64() / ramp.as_secs_f64())
                } else {
                    *factor
                }
            }
        }
    }
}

/// Which sample to fault, and how.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Injection {
    pub sample: String,
    pub fault: Fault,
}

/// What to replay.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ReplayOptions {
    /// Only this target; every recorded target when `None`.
    pub target: Option<String>,
    /// Only analysts with this id; every analyst when `None`.
    pub analyst: Option<String>,
    /// Also run a second pass with synthetic faults.
    pub inject: Option<Injection>,
    /// Keep each target's outage windows out of what the analysts learn,
    /// as the live analyst host does. `false` replays every probe.
    pub exclusion: bool,
    /// How long after recovery a window stays open.
    pub settle: Duration,
}

impl Default for ReplayOptions {
    /// Every target and analyst, no injection, with the live exclusion.
    fn default() -> Self {
        Self {
            target: None,
            analyst: None,
            inject: None,
            exclusion: true,
            settle: SETTLE,
        }
    }
}

/// The whole replay's result.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ReplayReport {
    /// The schema version of the database replayed.
    pub schema_version: i64,
    pub targets: Vec<TargetReport>,
    /// How long each availability metric's samples took to come back to
    /// normal after each recovery, in recorded order.
    pub recoveries: Vec<Recovery>,
}

/// How long one sample of one availability metric took to come back to
/// normal after a target's recovery.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Recovery {
    pub target: String,
    pub plugin: String,
    pub metric: String,
    pub sample: String,
    /// When the last failing availability metric of the target came back.
    pub recovered_at: DateTime<Utc>,
    /// From `recovered_at` to the first of three consecutive probes at or
    /// below normal; `None` without enough history or if it never returned.
    pub back_to_normal_after: Option<Duration>,
}

/// One target's analysts.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct TargetReport {
    pub target: String,
    pub analysts: Vec<AnalystReport>,
}

/// One analyst's measurement against one target's history.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct AnalystReport {
    pub plugin: String,
    pub analyst: String,
    /// The declared inputs this target never recorded; empty when it ran.
    pub not_applicable: Vec<String>,
    /// How many aligned vectors the analyst observed.
    pub samples: u64,
    /// When the first and last observed vector were recorded.
    pub span_start: Option<DateTime<Utc>>,
    pub span_end: Option<DateTime<Utc>>,
    /// When the analyst first reported `Ready`.
    pub warm_up_ended: Option<DateTime<Utc>>,
    pub episodes: Vec<ReplayEpisode>,
    pub episodes_per_day: f64,
    /// How many episodes a nearby down or degraded probe explains.
    pub explained: usize,
    /// The episodes nothing explains.
    pub false_positive_candidates: Vec<ReplayEpisode>,
    /// Every episode counted by the cause of the nearest diagnosed incident
    /// of the target within `EXPLAIN_WINDOW`, or `"uncategorised"`.
    pub by_cause: BTreeMap<String, u32>,
    /// Present when an injection was asked for and the analyst warmed up.
    pub injection: Option<InjectionReport>,
}

/// One episode the analyst raised during replay.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ReplayEpisode {
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
    pub count: u64,
    pub severity: String,
    pub summary: String,
    /// The latest signal's detail, such as the actual and expected values.
    pub detail: Option<String>,
}

impl From<&Episode> for ReplayEpisode {
    fn from(e: &Episode) -> Self {
        Self {
            first_at: e.first_at,
            last_at: e.last_at,
            count: e.count,
            severity: e.severity.tag().to_string(),
            summary: e.summary.clone(),
            detail: e.detail.clone(),
        }
    }
}

/// How the analyst did against injected faults.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct InjectionReport {
    pub faults: usize,
    pub detected: usize,
    pub detection_rate: f64,
    /// From fault start to the first signal inside the fault (the start of
    /// an episode that opened inside it); `None` if nothing was detected.
    pub median_delay_secs: Option<f64>,
}

/// Why a replay could not run.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("cannot open the database read-only: {0}")]
    Open(String),
    #[error("the database is schema version {found}, but this build reads version {expected}")]
    SchemaVersion { found: i64, expected: i64 },
    #[error("no recorded history for target {0:?}")]
    UnknownTarget(String),
    #[error("no installed plugin declares analyst {0:?}")]
    UnknownAnalyst(String),
    #[error("cannot read the database: {0}")]
    Query(String),
}

/// One recorded probe, as replay reads it.
struct Probe {
    at: DateTime<Utc>,
    plugin: String,
    metric: String,
    outcome: String,
    samples: Vec<(String, f64)>,
}

/// A finished cause-verifier diagnosis, as replay reads it: when its
/// incident started, and its cause.
struct Diagnosed {
    started_at: DateTime<Utc>,
    cause: Cause,
}

/// Replay `db`'s recorded history through `plugins`' analysts.
///
/// Read-only: the database file is never written. Deterministic for
/// deterministic analysts: the same database gives the same report.
pub async fn replay(
    db: &Path,
    plugins: &[Arc<dyn Plugin>],
    options: &ReplayOptions,
) -> Result<ReplayReport, ReplayError> {
    let path = db.to_path_buf();
    let conn = blocking(move || open_read_only(&path)).await??;
    let (conn, version) = with_conn(conn, schema_version).await?;
    let version = version?;
    if version != migrate::CURRENT_VERSION {
        return Err(ReplayError::SchemaVersion {
            found: version,
            expected: migrate::CURRENT_VERSION,
        });
    }

    if let Some(wanted) = &options.analyst {
        let declared = plugins
            .iter()
            .any(|p| p.intelligence().iter().any(|a| a.id() == wanted));
        if !declared {
            return Err(ReplayError::UnknownAnalyst(wanted.clone()));
        }
    }

    let (mut conn, targets) = with_conn(conn, target_ids).await?;
    let mut targets = targets?;
    if let Some(wanted) = &options.target {
        if !targets.contains(wanted) {
            return Err(ReplayError::UnknownTarget(wanted.clone()));
        }
        targets.retain(|t| t == wanted);
    }

    let availability: BTreeSet<(String, String)> = build_registry(plugins)
        .iter()
        .flat_map(|(plugin, metrics)| {
            metrics
                .iter()
                .filter(|m| m.is_availability())
                .map(move |m| (plugin.clone(), m.id().to_string()))
        })
        .collect();
    let exclusion = Exclusion {
        availability: &availability,
        settle: options.settle,
    };

    let mut reports = Vec::new();
    let mut recoveries = Vec::new();
    for target in targets {
        let id = target.clone();
        let (c, probes) = with_conn(conn, move |c| read_probes(c, &id)).await?;
        conn = c;
        let probes = probes?;
        let id = target.clone();
        let (c, diagnosed) = with_conn(conn, move |c| read_diagnosed(c, &id)).await?;
        conn = c;
        let diagnosed = diagnosed?;
        recoveries.extend(measure_recoveries(&target, &probes, &exclusion));
        let excluding = options.exclusion.then_some(&exclusion);
        reports.push(TargetReport {
            analysts: replay_target(&target, &probes, &diagnosed, plugins, options, excluding)
                .await,
            target,
        });
    }

    Ok(ReplayReport {
        schema_version: version,
        targets: reports,
        recoveries,
    })
}

/// Run blocking database work off the async runtime.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ReplayError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ReplayError::Query(e.to_string()))
}

/// Run `f` on the connection off the runtime, handing the connection back.
async fn with_conn<T: Send + 'static>(
    conn: Connection,
    f: impl FnOnce(&Connection) -> T + Send + 'static,
) -> Result<(Connection, T), ReplayError> {
    blocking(move || {
        let out = f(&conn);
        (conn, out)
    })
    .await
}

/// Open `path` read-only through a `file:` URI with `mode=ro`.
fn open_read_only(path: &Path) -> Result<Connection, ReplayError> {
    let raw = path
        .to_str()
        .ok_or_else(|| ReplayError::Open(format!("{} is not a UTF-8 path", path.display())))?;
    let uri = format!("file:{}?mode=ro", uri_escape(raw));
    Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| ReplayError::Open(format!("{}: {e}", path.display())))
}

/// Percent-encode the characters a `file:` URI path cannot carry literally:
/// `?` starts the query, `#` the fragment, and `%` itself starts an escape,
/// so a path containing a literal `%` would otherwise be misread.
fn uri_escape(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            _ => out.push(c),
        }
    }
    out
}

fn schema_version(conn: &Connection) -> Result<i64, ReplayError> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| ReplayError::Query(format!("user_version: {e}")))
}

fn target_ids(conn: &Connection) -> Result<Vec<String>, ReplayError> {
    let mut stmt = conn
        .prepare("SELECT DISTINCT target_id FROM probe_results ORDER BY target_id")
        .map_err(|e| ReplayError::Query(format!("targets: {e}")))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| ReplayError::Query(format!("targets: {e}")))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| ReplayError::Query(format!("targets: {e}")))
}

/// Every probe of `target`, on every metric, in recorded order, with its
/// samples in the order they were recorded.
fn read_probes(conn: &Connection, target: &str) -> Result<Vec<Probe>, ReplayError> {
    let err = |e: rusqlite::Error| ReplayError::Query(format!("probes of {target}: {e}"));
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.plugin_id, r.at, r.outcome, s.name, s.value, r.metric_id
               FROM probe_results r
               LEFT JOIN probe_samples s ON s.probe_id = r.id
              WHERE r.target_id = ?1
              ORDER BY r.at, r.id, s.rowid",
        )
        .map_err(err)?;
    let mut rows = stmt.query([target]).map_err(err)?;
    let mut probes: Vec<Probe> = Vec::new();
    let mut last_id: Option<i64> = None;
    while let Some(row) = rows.next().map_err(err)? {
        let id: i64 = row.get(0).map_err(err)?;
        if last_id != Some(id) {
            let secs: i64 = row.get(2).map_err(err)?;
            let at = Utc.timestamp_opt(secs, 0).single().ok_or_else(|| {
                ReplayError::Query(format!("probe {id} of {target} has an invalid time {secs}"))
            })?;
            probes.push(Probe {
                at,
                plugin: row.get(1).map_err(err)?,
                metric: row.get(6).map_err(err)?,
                outcome: row.get(3).map_err(err)?,
                samples: Vec::new(),
            });
            last_id = Some(id);
        }
        let name: Option<String> = row.get(4).map_err(err)?;
        let value: Option<f64> = row.get(5).map_err(err)?;
        if let (Some(name), Some(value), Some(probe)) = (name, value, probes.last_mut()) {
            probe.samples.push((name, value));
        }
    }
    Ok(probes)
}

/// Every finished cause-verifier diagnosis of `target`'s incidents, by
/// start. Empty when the database has no `diagnoses` table. A stored cause
/// this build cannot read is an error, never a guess.
fn read_diagnosed(conn: &Connection, target: &str) -> Result<Vec<Diagnosed>, ReplayError> {
    let err = |e: rusqlite::Error| ReplayError::Query(format!("diagnoses of {target}: {e}"));
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'diagnoses')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT started_at, verdict
               FROM diagnoses
              WHERE target_id = ?1 AND diagnoser = ?2 AND pending = 0 AND verdict IS NOT NULL
              ORDER BY started_at, plugin_id, metric_id",
        )
        .map_err(err)?;
    let mut rows = stmt.query([target, CAUSE_VERIFIER_ID]).map_err(err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(err)? {
        let secs: i64 = row.get(0).map_err(err)?;
        let verdict: String = row.get(1).map_err(err)?;
        let started_at = Utc.timestamp_opt(secs, 0).single().ok_or_else(|| {
            ReplayError::Query(format!(
                "a diagnosis of {target} has an invalid start {secs}"
            ))
        })?;
        let cause = serde_json::from_str::<serde_json::Value>(&verdict)
            .ok()
            .and_then(|v| v.get("cause")?.as_str().and_then(Cause::from_tag))
            .ok_or_else(|| {
                ReplayError::Query(format!(
                    "the diagnosis of {target} at {started_at} has an unreadable verdict {verdict:?}"
                ))
            })?;
        out.push(Diagnosed { started_at, cause });
    }
    Ok(out)
}

/// Every wanted analyst of every plugin, measured against one target.
async fn replay_target(
    target: &str,
    probes: &[Probe],
    diagnosed: &[Diagnosed],
    plugins: &[Arc<dyn Plugin>],
    options: &ReplayOptions,
    exclusion: Option<&Exclusion<'_>>,
) -> Vec<AnalystReport> {
    let target_id = TargetId(target.to_string());
    let incidents: Vec<DateTime<Utc>> = probes
        .iter()
        .filter(|p| p.outcome == "down" || p.outcome == "degraded")
        .map(|p| p.at)
        .collect();

    let mut reports = Vec::new();
    for plugin in plugins {
        let recorded: BTreeSet<&str> = probes
            .iter()
            .filter(|p| p.plugin == plugin.id())
            .flat_map(|p| p.samples.iter().map(|(n, _)| n.as_str()))
            .collect();
        let recorded: Vec<&str> = recorded.into_iter().collect();

        for mut analyst in plugin.intelligence() {
            let analyst_id = analyst.id().to_string();
            if options.analyst.as_ref().is_some_and(|a| *a != analyst_id) {
                continue;
            }
            let mut report = AnalystReport {
                plugin: plugin.id().to_string(),
                analyst: analyst_id.clone(),
                not_applicable: missing_inputs(analyst.inputs(), &recorded),
                samples: 0,
                span_start: None,
                span_end: None,
                warm_up_ended: None,
                episodes: Vec::new(),
                episodes_per_day: 0.0,
                explained: 0,
                false_positive_candidates: Vec::new(),
                by_cause: BTreeMap::new(),
                injection: None,
            };
            if !report.not_applicable.is_empty() {
                reports.push(report);
                continue;
            }

            let pass = run_pass(analyst.as_mut(), &target_id, probes, None, exclusion).await;
            report.samples = pass.samples;
            report.span_start = pass.span.map(|(start, _)| start);
            report.span_end = pass.span.map(|(_, end)| end);
            report.warm_up_ended = pass.warm_up_ended;
            report.episodes_per_day = per_day(pass.episodes.len(), pass.span);
            for episode in &pass.episodes {
                let e = ReplayEpisode::from(episode);
                *report
                    .by_cause
                    .entry(cause_of(episode, diagnosed).to_string())
                    .or_default() += 1;
                if explained(episode, &incidents) {
                    report.explained += 1;
                } else {
                    report.false_positive_candidates.push(e.clone());
                }
                report.episodes.push(e);
            }

            if let (Some(injection), Some(warm), Some((_, end))) =
                (&options.inject, pass.warm_up_ended, pass.span)
            {
                let fresh = plugin
                    .intelligence()
                    .into_iter()
                    .find(|a| a.id() == analyst_id);
                if let Some(mut fresh) = fresh {
                    report.injection = Some(
                        inject(
                            fresh.as_mut(),
                            &target_id,
                            probes,
                            injection,
                            (warm, end),
                            exclusion,
                        )
                        .await,
                    );
                }
            }
            reports.push(report);
        }
    }
    reports
}

/// How a pass keeps outages out: which metrics are availability metrics,
/// and how long a window settles.
struct Exclusion<'a> {
    availability: &'a BTreeSet<(String, String)>,
    settle: Duration,
}

impl Exclusion<'_> {
    /// A fresh window for one pass over one target's history.
    fn window(&self) -> ExclusionWindow {
        ExclusionWindow::new(self.settle)
    }

    /// Offer `probe` to `window`, exactly as the live host offers a result.
    fn admit(&self, window: &mut ExclusionWindow, probe: &Probe) -> Admit {
        let key = (probe.plugin.clone(), probe.metric.clone());
        let availability = self.availability.contains(&key);
        window.admit(
            &probe.plugin,
            &probe.metric,
            availability,
            &probe.recorded_outcome(),
            probe.at,
        )
    }
}

impl Probe {
    /// An `Outcome` standing for the stored tag. The window reads only
    /// `is_success`, which the tag alone decides: `up` and `degraded` are
    /// successes. Every other tag (`down`, `unmeasured`, `skipped`, or one
    /// this build does not know) is not, so it opens a window, which only
    /// ever costs learning.
    fn recorded_outcome(&self) -> Outcome {
        match self.outcome.as_str() {
            "up" => Outcome::Up { status: 0 },
            "degraded" => Outcome::Degraded {
                status: 0,
                reason: None,
            },
            other => Outcome::Unmeasured {
                reason: format!("recorded {other}"),
            },
        }
    }
}

/// What one pass of an analyst over a target's history produced.
struct Pass {
    samples: u64,
    span: Option<(DateTime<Utc>, DateTime<Utc>)>,
    warm_up_ended: Option<DateTime<Utc>>,
    episodes: Vec<Episode>,
    /// When the analyst returned at least one signal, in time order.
    signal_times: Vec<DateTime<Utc>>,
}

/// Synthetic faults for a second pass: which sample, how, and where.
struct Faults<'a> {
    sample: &'a str,
    fault: &'a Fault,
    starts: &'a [DateTime<Utc>],
}

impl Faults<'_> {
    /// The multiplier for `name` at `at`: `1.0` outside every fault.
    fn multiplier(&self, name: &str, at: DateTime<Utc>) -> f64 {
        if name != self.sample {
            return 1.0;
        }
        let total = self.fault.total();
        for start in self.starts {
            if let Ok(elapsed) = at.signed_duration_since(*start).to_std() {
                if elapsed < total {
                    return self.fault.multiplier(elapsed);
                }
            }
        }
        1.0
    }
}

/// Feed `probes` through a fresh bus into `analyst`, folding its signals
/// into episodes, exactly as the live runner and store do.
async fn run_pass(
    analyst: &mut dyn Analyst,
    target: &TargetId,
    probes: &[Probe],
    faults: Option<&Faults<'_>>,
    exclusion: Option<&Exclusion<'_>>,
) -> Pass {
    let mut bus = SampleBus::new(analyst.inputs());
    let mut window = exclusion.map(Exclusion::window);
    let mut pass = Pass {
        samples: 0,
        span: None,
        warm_up_ended: None,
        episodes: Vec::new(),
        signal_times: Vec::new(),
    };
    let mut open: Option<Episode> = None;

    for probe in probes {
        if let (Some(exclusion), Some(window)) = (exclusion, window.as_mut()) {
            match exclusion.admit(window, probe) {
                Admit::Exclude => continue,
                Admit::LearnAfterGap => bus.reset(),
                Admit::Learn => {}
            }
        }
        // Every sample reaches the bus; the probe's last emission is
        // observed, once, as `AnalystRunner::feed` does.
        let mut emitted = None;
        for (name, value) in &probe.samples {
            let value = match faults {
                Some(f) => value * f.multiplier(name, probe.at),
                None => *value,
            };
            if let Some(v) = bus.observe(name, value, probe.at) {
                emitted = Some(v);
            }
        }
        let Some((vector, dt)) = emitted else {
            continue;
        };

        pass.samples += 1;
        pass.span = Some(match pass.span {
            Some((start, _)) => (start, probe.at),
            None => (probe.at, probe.at),
        });
        let signals = analyst.observe(target, &vector, dt).await;
        if pass.warm_up_ended.is_none() && analyst.status(target) == AnalystStatus::Ready {
            pass.warm_up_ended = Some(probe.at);
        }
        if !signals.is_empty() {
            pass.signal_times.push(probe.at);
        }
        for signal in &signals {
            match extend_or_open(open.as_ref(), signal, probe.at) {
                EpisodeWrite::Extend(e) => open = Some(e),
                EpisodeWrite::Open(e) => {
                    if let Some(previous) = open.replace(e) {
                        pass.episodes.push(previous);
                    }
                }
            }
        }
    }
    if let Some(last) = open {
        pass.episodes.push(last);
    }
    pass
}

/// Episodes per day over `span`; `0.0` for an empty or zero-length span.
fn per_day(episodes: usize, span: Option<(DateTime<Utc>, DateTime<Utc>)>) -> f64 {
    let Some((start, end)) = span else {
        return 0.0;
    };
    let secs = (end - start).num_seconds();
    if secs <= 0 {
        return 0.0;
    }
    episodes as f64 / (secs as f64 / 86_400.0)
}

/// Whether a down or degraded probe lies within `EXPLAIN_WINDOW` of `episode`.
fn explained(episode: &Episode, incidents: &[DateTime<Utc>]) -> bool {
    let window = chrono::Duration::from_std(EXPLAIN_WINDOW).unwrap_or(chrono::Duration::MAX);
    let from = episode.first_at - window;
    let to = episode.last_at + window;
    incidents.iter().any(|at| *at >= from && *at <= to)
}

/// The cause of the diagnosed incident nearest `episode` within
/// `EXPLAIN_WINDOW`, or `UNCATEGORISED`. An incident that started inside the
/// episode is at distance zero; of equally near ones, the earliest wins.
fn cause_of(episode: &Episode, diagnosed: &[Diagnosed]) -> &'static str {
    let window = chrono::Duration::from_std(EXPLAIN_WINDOW).unwrap_or(chrono::Duration::MAX);
    diagnosed
        .iter()
        .filter_map(|d| {
            let distance = if d.started_at < episode.first_at {
                episode.first_at - d.started_at
            } else if d.started_at > episode.last_at {
                d.started_at - episode.last_at
            } else {
                chrono::Duration::zero()
            };
            (distance <= window).then_some((distance, d.cause))
        })
        .min_by_key(|(distance, _)| *distance)
        .map_or(UNCATEGORISED, |(_, cause)| cause.tag())
}

/// Run a second pass with `INJECTED_FAULTS` faults spread evenly across the
/// post-warm-up history, and measure which the analyst caught and how fast.
async fn inject(
    analyst: &mut dyn Analyst,
    target: &TargetId,
    probes: &[Probe],
    injection: &Injection,
    (warm_up_ended, span_end): (DateTime<Utc>, DateTime<Utc>),
    exclusion: Option<&Exclusion<'_>>,
) -> InjectionReport {
    let after_warm_up = span_end - warm_up_ended;
    let slots = i32::try_from(INJECTED_FAULTS + 1).unwrap_or(i32::MAX);
    let starts: Vec<DateTime<Utc>> = (1..=slots)
        .take(INJECTED_FAULTS)
        .map(|k| warm_up_ended + after_warm_up * k / slots)
        .collect();
    let faults = Faults {
        sample: &injection.sample,
        fault: &injection.fault,
        starts: &starts,
    };
    let pass = run_pass(analyst, target, probes, Some(&faults), exclusion).await;

    let total =
        chrono::Duration::from_std(injection.fault.total()).unwrap_or(chrono::Duration::MAX);
    // A fault is detected when an episode overlaps it through a signal
    // inside it: an episode that opens during the fault, or one already
    // open that the fault's signals keep open. The delay runs to the first
    // such signal, which is the episode's start when it opened inside.
    let mut delays: Vec<f64> = starts
        .iter()
        .filter_map(|start| {
            pass.signal_times
                .iter()
                .find(|at| **at >= *start && **at <= *start + total)
                .map(|at| (*at - *start).num_milliseconds() as f64 / 1_000.0)
        })
        .collect();
    delays.sort_by(f64::total_cmp);

    let detected = delays.len();
    InjectionReport {
        faults: INJECTED_FAULTS,
        detected,
        detection_rate: detected as f64 / INJECTED_FAULTS as f64,
        median_delay_secs: median(&delays),
    }
}

/// One recovery still being measured.
struct Pending {
    recovery: Recovery,
    /// The sample's normal: the p90 of its learned values before the window.
    normal: f64,
    /// Consecutive probes at or below normal so far, and when the run began.
    run: usize,
    run_start: Option<DateTime<Utc>>,
}

/// How long each availability metric's samples took to come back to normal
/// after each of `target`'s recoveries, in recorded order.
///
/// The windows are the ones `exclusion` derives, whether or not the replay
/// excludes them, so the measurement does not depend on `--no-exclusion`.
fn measure_recoveries(target: &str, probes: &[Probe], exclusion: &Exclusion<'_>) -> Vec<Recovery> {
    // The latest learned values of each (plugin, metric, sample).
    let mut learned: BTreeMap<(String, String, String), VecDeque<f64>> = BTreeMap::new();
    let mut pending: Vec<Pending> = Vec::new();
    let mut done: Vec<Recovery> = Vec::new();
    let mut window = exclusion.window();

    for probe in probes {
        let was_failing = window.is_failing();
        let admit = exclusion.admit(&mut window, probe);
        let failing = window.is_failing();
        let key = (probe.plugin.clone(), probe.metric.clone());
        let availability = exclusion.availability.contains(&key);

        if !was_failing && failing {
            // A new window opens: a recovery still unmeasured never returned.
            done.extend(pending.drain(..).map(|p| p.recovery));
        }

        if availability {
            let success = probe.recorded_outcome().is_success();
            for p in pending
                .iter_mut()
                .filter(|p| p.recovery.plugin == probe.plugin && p.recovery.metric == probe.metric)
            {
                let value = probe
                    .samples
                    .iter()
                    .find(|(name, _)| *name == p.recovery.sample)
                    .map(|(_, v)| *v);
                match value {
                    Some(v) if success && v <= p.normal => {
                        if p.run == 0 {
                            p.run_start = Some(probe.at);
                        }
                        p.run += 1;
                    }
                    _ => {
                        p.run = 0;
                        p.run_start = None;
                    }
                }
                if p.run >= RECOVERY_RUN {
                    p.recovery.back_to_normal_after = p
                        .run_start
                        .and_then(|start| (start - p.recovery.recovered_at).to_std().ok());
                }
            }
            let (finished, still): (Vec<Pending>, Vec<Pending>) = pending
                .into_iter()
                .partition(|p| p.recovery.back_to_normal_after.is_some());
            done.extend(finished.into_iter().map(|p| p.recovery));
            pending = still;

            // Every sample seen gets an entry, so one with too few learned
            // values is still reported, as `None`.
            for (name, value) in &probe.samples {
                let values = learned
                    .entry((probe.plugin.clone(), probe.metric.clone(), name.clone()))
                    .or_default();
                if admit != Admit::Exclude {
                    values.push_back(*value);
                    if values.len() > RECOVERY_BASELINE {
                        values.pop_front();
                    }
                }
            }
        }

        if was_failing && !failing {
            for ((plugin, metric, sample), values) in &learned {
                let recovery = Recovery {
                    target: target.to_string(),
                    plugin: plugin.clone(),
                    metric: metric.clone(),
                    sample: sample.clone(),
                    recovered_at: probe.at,
                    back_to_normal_after: None,
                };
                if values.len() < RECOVERY_MIN_BASELINE {
                    done.push(recovery);
                    continue;
                }
                let mut p = Pending {
                    recovery,
                    normal: p90(values),
                    run: 0,
                    run_start: None,
                };
                // The recovering probe is the first that can count.
                if probe.plugin == p.recovery.plugin && probe.metric == p.recovery.metric {
                    if let Some((_, v)) =
                        probe.samples.iter().find(|(n, _)| *n == p.recovery.sample)
                    {
                        if *v <= p.normal {
                            p.run = 1;
                            p.run_start = Some(probe.at);
                        }
                    }
                }
                pending.push(p);
            }
        }
    }
    done.extend(pending.into_iter().map(|p| p.recovery));
    done.sort_by_key(|r| r.recovered_at);
    done
}

/// The 90th percentile of `values` by nearest rank; `values` is non-empty.
fn p90(values: &VecDeque<f64>) -> f64 {
    let mut sorted: Vec<f64> = values.iter().copied().collect();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len() * 9).div_ceil(10).max(1);
    sorted.get(rank - 1).copied().unwrap_or(f64::NAN)
}

/// The median of sorted `values`: the mean of the two middle values for an
/// even count, `None` when empty.
fn median(values: &[f64]) -> Option<f64> {
    let n = values.len();
    if n == 0 {
        return None;
    }
    if n % 2 == 1 {
        values.get(n / 2).copied()
    } else {
        Some((values.get(n / 2 - 1)? + values.get(n / 2)?) / 2.0)
    }
}
