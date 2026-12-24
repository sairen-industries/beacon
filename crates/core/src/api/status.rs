//! Read endpoints: status, target list, history, signals, analyst status.
//!
//! Rationale: `/api/status` joins every applicable (plugin, metric)'s state
//! with its latest probe so the dashboard makes one call rather than one per
//! target or per metric. No plugin or metric is named here: the set of pairs
//! comes from the plugin registry on each request, filtered per target by the
//! same predicate the scheduler uses (see `crate::plugin::applicable_metrics`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::errors::{json_not_found, store_error_response};
use crate::api::AppState;
use crate::domain::{DownReason, Target, TargetId, TargetKey};
use crate::plugin::{applicable, applicable_metrics, build_registry, Metric, Sample, Unit};
use crate::store::{OutcomeCounts, SignalRow, StatusRow, UptimeRow};

/// Liveness response.
#[derive(Serialize)]
pub struct Health {
    /// Always "ok" when the process is serving.
    pub status: &'static str,
}

/// Liveness probe, also used as the container HEALTHCHECK.
pub async fn health() -> Json<Health> {
    Json(Health { status: "ok" })
}

/// A target's configuration as the GUI sees it: identity plus resolved tuning.
///
/// These are the resolved values (after `[defaults]`), which is what
/// `to_section` on the write side treats as "the current configuration" when
/// merging an edit that omitted a field — so the edit form (via
/// `GET /api/targets`) and the dashboard report identical values.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TargetConfig {
    /// Target name, which is also its id.
    pub name: String,
    /// What the target points at (`Address::display`): a URL with
    /// credentials removed, `host` / `host:port`, or the literal
    /// `heartbeat` (never the token).
    pub address: String,
    /// The address kind: `"url"`, `"host"` or `"heartbeat"`.
    pub kind: String,
    /// Resolved probe interval, as a human duration.
    pub interval: String,
    /// Resolved total request timeout, as a human duration.
    pub timeout: String,
    /// Resolved consecutive-failure threshold.
    pub failure_threshold: u32,
    /// Resolved consecutive-recovery threshold.
    pub recovery_threshold: u32,
    /// Resolved consecutive-degraded-sample threshold.
    pub degraded_threshold: u32,
    /// Resolved minimum gap between alerts, as a human duration.
    pub alert_cooldown: String,
}

impl From<&Target> for TargetConfig {
    fn from(t: &Target) -> Self {
        Self {
            name: t.name.clone(),
            address: t.address.display(),
            kind: t.address.kind().to_string(),
            interval: humantime::format_duration(t.interval).to_string(),
            timeout: humantime::format_duration(t.timeout).to_string(),
            failure_threshold: t.failure_threshold,
            recovery_threshold: t.recovery_threshold,
            degraded_threshold: t.degraded_threshold,
            alert_cooldown: humantime::format_duration(t.alert_cooldown).to_string(),
        }
    }
}

/// One metric's confirmed state and latest probe, for one target.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MetricStatus {
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// Confirmed health state tag; "unknown" if never evaluated.
    pub state: String,
    /// When the metric entered that state, RFC 3339. A Down counts from the
    /// first failing probe of its current down run, as its alert does (after
    /// Down, Degraded and Down again, later than its incident's start); any
    /// other state from the probe that confirmed it.
    pub since: Option<String>,
    /// When the most recent probe completed, RFC 3339.
    pub last_probe_at: Option<String>,
    /// Most recent outcome tag.
    pub last_outcome: Option<String>,
    /// Most recent round-trip latency.
    pub last_latency_ms: Option<i64>,
    /// Samples from the most recent probe, keyed by name. A `BTreeMap` so key
    /// order is stable between polls.
    pub samples: BTreeMap<String, f64>,
    /// Why the latest probe was down, unmeasured or skipped, readable;
    /// `None` after a success.
    pub last_reason: Option<String>,
    /// When the open BEACON fault began, RFC 3339; `None` when none is open.
    /// A BEACON fault is BEACON's own inability to measure, never the site's
    /// state.
    pub beacon_fault_since: Option<String>,
    /// The metric's declared samples, in declared order, each with its unit
    /// and label. The dashboard's chart opens on the first of them present
    /// in `samples` (the latest probe), else on the first declared;
    /// `samples` above is a sorted map and cannot carry this order.
    pub declared_samples: Vec<SampleView>,
}

/// One declared sample as the dashboard reads it: the stored name, its unit
/// and the name a person reads.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SampleView {
    /// Stored name, the key in `samples` and in history rows.
    pub name: String,
    /// What the number measures.
    pub unit: Unit,
    /// The name a person reads.
    pub label: String,
}

impl From<&Sample> for SampleView {
    fn from(s: &Sample) -> Self {
        Self {
            name: s.name.to_string(),
            unit: s.unit,
            label: s.label.to_string(),
        }
    }
}

/// A stored reason as a person reads it: a `DownReason` is stored as JSON and
/// shown through its `Display` ("dns resolution failed"), and an unmeasured
/// reason is stored as the text to show.
fn readable_reason(raw: &str) -> String {
    serde_json::from_str::<DownReason>(raw).map_or_else(|_| raw.to_string(), |r| r.to_string())
}

impl MetricStatus {
    fn from_row(plugin: &str, metric: &dyn Metric, row: Option<&StatusRow>) -> Self {
        let declared_samples = metric.samples().iter().map(SampleView::from).collect();
        let metric = metric.id();
        match row {
            Some(r) => Self {
                plugin: plugin.to_string(),
                metric: metric.to_string(),
                state: r.state.tag().to_string(),
                since: Some(r.entered().to_rfc3339()),
                last_probe_at: r.last_probe_at.map(|t| t.to_rfc3339()),
                last_outcome: r.last_outcome.clone(),
                last_latency_ms: r.last_latency_ms,
                samples: r.last_samples.iter().cloned().collect(),
                last_reason: r.last_reason.as_deref().map(readable_reason),
                beacon_fault_since: r.fault_since.map(|t| t.to_rfc3339()),
                declared_samples,
            },
            // Registered but never evaluated: present as "unknown", never
            // omitted — omission would read as "not monitored". This is not
            // an hour-long window even for an hourly metric like TLS:
            // `tokio::time::interval`'s first tick fires immediately, so a
            // metric is probed as soon as its task spawns, and this branch is
            // only reached in the brief moment between a target being added
            // and its first probe completing.
            None => Self {
                plugin: plugin.to_string(),
                metric: metric.to_string(),
                state: "unknown".to_string(),
                since: None,
                last_probe_at: None,
                last_outcome: None,
                last_latency_ms: None,
                samples: BTreeMap::new(),
                last_reason: None,
                beacon_fault_since: None,
                declared_samples,
            },
        }
    }

    /// A metric of a target that is configured but not running: unknown,
    /// with no probe fields, and `last_reason` "not running: <reason>".
    ///
    /// `last_outcome` is "unmeasured", which is true, since BEACON is not
    /// measuring the target, and which is what makes the unchanged
    /// dashboard's overview draw it as a grey problem card with the reason.
    /// No probe time is given: none was taken.
    fn not_running(plugin: &str, metric: &dyn Metric, reason: &str) -> Self {
        Self {
            plugin: plugin.to_string(),
            metric: metric.id().to_string(),
            state: "unknown".to_string(),
            since: None,
            last_probe_at: None,
            last_outcome: Some("unmeasured".to_string()),
            last_latency_ms: None,
            samples: BTreeMap::new(),
            last_reason: Some(format!("not running: {reason}")),
            beacon_fault_since: None,
            declared_samples: metric.samples().iter().map(SampleView::from).collect(),
        }
    }
}

/// One target as the dashboard sees it: its config plus every metric's state.
///
/// Deliberately has no target-level state: an "overall" rollup would force an
/// arbitrary choice between metrics, and each metric view reads its own.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TargetStatus {
    #[serde(flatten)]
    pub config: TargetConfig,
    /// One entry per applicable (plugin, metric), in registry order.
    pub metrics: Vec<MetricStatus>,
}

/// Every target with every applicable (plugin, metric)'s state and latest
/// probe. A target the supervisor reports as configured but not running
/// lists every metric through `MetricStatus::not_running`, whatever was
/// stored: a stored state is not current when nothing probes it.
pub async fn status(
    State(state): State<AppState>,
) -> Result<Json<Vec<TargetStatus>>, (StatusCode, String)> {
    let rows = state
        .store
        .status()
        .await
        .map_err(|e| store_error_response("/api/status", &e))?;
    let not_running: HashMap<TargetId, String> = state
        .supervisor
        .not_running()
        .await
        .into_iter()
        .map(|n| (n.id, n.reason))
        .collect();
    let targets = state.targets.read().await;
    let by_key: HashMap<(&str, &str, &str), &StatusRow> = rows
        .iter()
        .map(|r| {
            (
                (
                    r.target_id.0.as_str(),
                    r.plugin_id.as_str(),
                    r.metric_id.as_str(),
                ),
                r,
            )
        })
        .collect();

    // Rows are looked up by applicable pair, so a stored row whose plugin or
    // metric is no longer registered, or no longer applies to the target, is
    // dropped rather than shown.
    let out = targets
        .iter()
        .map(|t| TargetStatus {
            config: TargetConfig::from(t),
            metrics: applicable_metrics(&state.plugins, t)
                .iter()
                .map(|(plugin, metric)| {
                    if let Some(reason) = not_running.get(&t.id) {
                        return MetricStatus::not_running(plugin, metric.as_ref(), reason);
                    }
                    let row = by_key
                        .get(&(t.id.0.as_str(), plugin.as_str(), metric.id()))
                        .copied();
                    MetricStatus::from_row(plugin, metric.as_ref(), row)
                })
                .collect(),
        })
        .collect();

    Ok(Json(out))
}

/// The configured target list: config only, no state.
///
/// Every tuning field is included, not just name and URL: this powers the
/// edit form's pre-fill, and a field the operator cannot see is a field they
/// can silently blank out on save.
pub async fn targets(State(state): State<AppState>) -> Json<Vec<TargetConfig>> {
    let targets = state.targets.read().await;
    Json(targets.iter().map(TargetConfig::from).collect())
}

/// Which series to read, how much of it, and from how far back.
#[derive(Deserialize)]
pub struct HistoryQuery {
    /// Plugin id; required.
    pub plugin: Option<String>,
    /// Metric id within that plugin; required.
    pub metric: Option<String>,
    /// Page size; defaults to 100, clamped to 1..=1000 by the store.
    pub limit: Option<i64>,
    /// Paging cursor: an RFC 3339 time, and only rows strictly older than
    /// it come back. Omitted, the page starts at the newest row. A
    /// malformed value is a 400 rather than ignored, because an ignored
    /// cursor would silently repeat the first page.
    pub before: Option<String>,
}

/// One historical probe.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HistoryEntry {
    /// When the probe completed, RFC 3339.
    pub at: String,
    /// Outcome tag.
    pub outcome: String,
    /// HTTP status, absent for a transport failure or an unmeasured or
    /// skipped probe.
    pub status: Option<i64>,
    /// Why it was down, degraded, unmeasured or skipped, as readable text
    /// (a stored `DownReason` is rendered as `last_reason` renders it);
    /// absent when the probe gave none.
    pub reason: Option<String>,
    /// Round-trip latency.
    pub latency_ms: Option<i64>,
    /// Samples recorded with this probe, keyed by name.
    pub samples: BTreeMap<String, f64>,
}

/// Probe history for one (target, plugin, metric), newest first.
///
/// `plugin` and `metric` are required rather than defaulted: a default would
/// keep a hardcoded metric alive in core, and returning every metric would
/// interleave unrelated series into one list.
pub async fn history(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Vec<HistoryEntry>>, (StatusCode, String)> {
    let (plugin, metric) = required_pair(q.plugin, q.metric)?;
    resolve_metric(&state, &id, &plugin, &metric).await?;
    let before = q
        .before
        .as_deref()
        .map(|b| {
            DateTime::parse_from_rfc3339(b)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| {
                    (
                        StatusCode::BAD_REQUEST,
                        "before must be an RFC 3339 time".to_string(),
                    )
                })
        })
        .transpose()?;

    let key = TargetKey::new(TargetId(id), plugin, metric);
    let rows = state
        .store
        .history(&key, q.limit.unwrap_or(100), before)
        .await
        .map_err(|e| store_error_response("/api/targets/{id}/history", &e))?;

    Ok(Json(
        rows.into_iter()
            .map(|r| HistoryEntry {
                at: r.at.to_rfc3339(),
                outcome: r.outcome,
                status: r.status,
                reason: r.reason.as_deref().map(readable_reason),
                latency_ms: r.latency_ms,
                samples: r.samples.into_iter().collect(),
            })
            .collect(),
    ))
}

/// Which sample to chart, and over how long.
#[derive(Deserialize)]
pub struct SeriesQuery {
    /// Plugin id; required.
    pub plugin: Option<String>,
    /// Metric id within that plugin; required.
    pub metric: Option<String>,
    /// One of the metric's declared samples; required.
    pub sample: Option<String>,
    /// `24h`, `7d` or `30d`; defaults to `24h`.
    pub range: Option<String>,
}

/// One sample's readings over a range, bucketed for a chart.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SeriesResponse {
    /// The range served: `24h`, `7d` or `30d`.
    pub range: String,
    /// Width of each bucket, in seconds.
    pub bucket_secs: i64,
    /// Buckets with at least one reading, oldest first.
    pub points: Vec<SeriesPointView>,
}

/// One bucket of a series.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SeriesPointView {
    /// Bucket start, RFC 3339, a multiple of `bucket_secs` since the epoch.
    pub at: String,
    /// Smallest reading in the bucket.
    pub min: f64,
    /// Mean of the bucket's readings.
    pub avg: f64,
    /// Largest reading in the bucket.
    pub max: f64,
    /// How many readings the bucket holds.
    pub count: u64,
}

/// A chart range's window and bucket width in seconds: `24h` is 5-minute
/// buckets, `7d` hourly and `30d` 4-hourly, about 180-290 points each.
/// `None` for any other range.
pub fn range_bucket(range: &str) -> Option<(chrono::Duration, i64)> {
    match range {
        "24h" => Some((chrono::Duration::hours(24), 300)),
        "7d" => Some((chrono::Duration::days(7), 3_600)),
        "30d" => Some((chrono::Duration::days(30), 14_400)),
        _ => None,
    }
}

/// One declared sample of one (target, plugin, metric), bucketed over a
/// range, oldest first.
///
/// `plugin` and `metric` are validated as `history` validates them, and
/// `sample` must be one the metric declares, so a typo is a 400 naming the
/// allowed samples rather than an empty chart that reads as "no data".
pub async fn series(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<SeriesQuery>,
) -> Result<Json<SeriesResponse>, (StatusCode, String)> {
    let (plugin, metric_id) = required_pair(q.plugin, q.metric)?;
    let metric = resolve_metric(&state, &id, &plugin, &metric_id).await?;
    let declared = metric.samples();
    let sample = match q.sample {
        Some(s) if declared.iter().any(|d| d.name == s) => s,
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "sample {} is not declared by {plugin}/{metric_id}; allowed: {}",
                    other.as_deref().unwrap_or("(none)"),
                    declared
                        .iter()
                        .map(|d| d.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ))
        }
    };
    let range = q.range.unwrap_or_else(|| "24h".to_string());
    let Some((window, bucket_secs)) = range_bucket(&range) else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("range {range} is not one of 24h, 7d, 30d"),
        ));
    };

    let key = TargetKey::new(TargetId(id), plugin, metric_id);
    let points = state
        .store
        .series(&key, &sample, Utc::now() - window, bucket_secs)
        .await
        .map_err(|e| store_error_response("/api/targets/{id}/series", &e))?;

    Ok(Json(SeriesResponse {
        range,
        bucket_secs,
        points: points
            .into_iter()
            .map(|p| SeriesPointView {
                at: p.at.to_rfc3339(),
                min: p.min,
                avg: p.avg,
                max: p.max,
                count: p.count,
            })
            .collect(),
    }))
}

/// Uptime for one (target, plugin, metric) over the last day, week and month.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UptimeEntry {
    /// Target id.
    pub target: String,
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// One window per range.
    pub windows: UptimeWindows,
}

/// The three uptime windows, keyed as the dashboard's range buttons are.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UptimeWindows {
    /// The last 24 hours.
    #[serde(rename = "24h")]
    pub day: UptimeWindow,
    /// The last 7 days.
    #[serde(rename = "7d")]
    pub week: UptimeWindow,
    /// The last 30 days.
    #[serde(rename = "30d")]
    pub month: UptimeWindow,
}

/// Counted probes in one window.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UptimeWindow {
    /// Probes that were up or degraded.
    pub up: u64,
    /// Probes that were up, degraded or down.
    pub counted: u64,
    /// `up / counted * 100`, or `None` when nothing was counted.
    pub pct: Option<f64>,
}

impl From<OutcomeCounts> for UptimeWindow {
    /// Degraded counts as up; unmeasured and skipped were never counted by
    /// the store, so a window of only those is `pct: None`, never 0%.
    fn from(c: OutcomeCounts) -> Self {
        let up = c.up + c.degraded;
        let counted = up + c.down;
        Self {
            up,
            counted,
            pct: (counted > 0).then(|| up as f64 * 100.0 / counted as f64),
        }
    }
}

/// Uptime for every configured target and applicable metric, in the same
/// order as `/api/status`.
///
/// A pair with no counted probe is still listed, with every window at zero
/// counted and `pct: null`, so "no data" is never mistaken for "not
/// monitored". A stored row for an unconfigured target or an inapplicable
/// metric is dropped, as `/api/status` drops it.
pub async fn uptime(
    State(state): State<AppState>,
) -> Result<Json<Vec<UptimeEntry>>, (StatusCode, String)> {
    let rows = state
        .store
        .uptime(Utc::now())
        .await
        .map_err(|e| store_error_response("/api/uptime", &e))?;
    let targets = state.targets.read().await;
    let by_key: HashMap<(&str, &str, &str), &UptimeRow> = rows
        .iter()
        .map(|r| {
            (
                (
                    r.key.target.0.as_str(),
                    r.key.plugin.as_str(),
                    r.key.metric.as_str(),
                ),
                r,
            )
        })
        .collect();

    let out = targets
        .iter()
        .flat_map(|t| {
            applicable_metrics(&state.plugins, t)
                .into_iter()
                .map(|(plugin, metric)| {
                    let row = by_key
                        .get(&(t.id.0.as_str(), plugin.as_str(), metric.id()))
                        .copied();
                    let (day, week, month) =
                        row.map_or_else(Default::default, |r| (r.day, r.week, r.month));
                    UptimeEntry {
                        target: t.id.0.clone(),
                        plugin,
                        metric: metric.id().to_string(),
                        windows: UptimeWindows {
                            day: day.into(),
                            week: week.into(),
                            month: month.into(),
                        },
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();

    Ok(Json(out))
}

/// `plugin` and `metric` from a query string, or a 400 when either is
/// missing.
fn required_pair(
    plugin: Option<String>,
    metric: Option<String>,
) -> Result<(String, String), (StatusCode, String)> {
    match (plugin, metric) {
        (Some(p), Some(m)) => Ok((p, m)),
        _ => Err((
            StatusCode::BAD_REQUEST,
            "plugin and metric query parameters are required".into(),
        )),
    }
}

/// The registered metric `plugin`/`metric`, validated for target `id` the
/// way every per-metric read validates it: 400 when the pair is not
/// registered, 404 when it does not apply to the configured target.
///
/// A metric that does not apply to a configured target has no readings and
/// never will. 404, not an empty body, so a caller can tell "does not apply"
/// from "nothing recorded yet". An unconfigured id is left to the store.
async fn resolve_metric(
    state: &AppState,
    id: &str,
    plugin: &str,
    metric: &str,
) -> Result<Arc<dyn Metric>, (StatusCode, String)> {
    let registry = build_registry(&state.plugins);
    let Some(registered) = registry
        .iter()
        .filter(|(p, _)| p == plugin)
        .flat_map(|(_, metrics)| metrics)
        .find(|m| m.id() == metric)
        .cloned()
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("no registered metric {plugin}/{metric}"),
        ));
    };
    let targets = state.targets.read().await;
    let Some(target) = targets.iter().find(|t| t.id.0 == id) else {
        return Ok(registered);
    };
    applicable(&registry, target)
        .into_iter()
        .find(|(p, m)| p == plugin && m.id() == metric)
        .map(|(_, m)| m)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("{plugin}/{metric} does not apply to target {id}"),
            )
        })
}

/// Paging for signals.
#[derive(Deserialize)]
pub struct SignalsQuery {
    /// Page size; defaults to 50, clamped to 1..=1000 by the store.
    pub limit: Option<i64>,
}

/// One episode of advisory signals. Informs; never a verdict.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SignalEntry {
    /// Target the episode is about.
    pub target: String,
    /// When the episode's first signal was observed, RFC 3339.
    pub first_at: String,
    /// When the episode's latest signal was observed, RFC 3339.
    pub last_at: String,
    /// How many signals the episode holds.
    pub count: u64,
    /// Plugin whose analyst produced it.
    pub plugin: String,
    /// Analyst id within that plugin.
    pub analyst: String,
    /// "info", "warning" or "critical".
    pub severity: String,
    /// One-line summary.
    pub summary: String,
    /// Optional longer explanation.
    pub detail: Option<String>,
}

/// Recent advisory signals for one target, newest first, across every plugin.
///
/// A separate read from `/api/status` on purpose, for the same reason signals
/// are a separate table: they must never be joined into a health view by
/// accident.
pub async fn signals(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<SignalsQuery>,
) -> Result<Json<Vec<SignalEntry>>, (StatusCode, String)> {
    let rows = state
        .store
        .signals(&TargetId(id), q.limit.unwrap_or(50))
        .await
        .map_err(|e| store_error_response("/api/targets/{id}/signals", &e))?;

    Ok(Json(rows.into_iter().map(SignalEntry::from).collect()))
}

impl From<SignalRow> for SignalEntry {
    fn from(r: SignalRow) -> Self {
        Self {
            target: r.target_id.0,
            first_at: r.first_at.to_rfc3339(),
            last_at: r.last_at.to_rfc3339(),
            count: r.count,
            plugin: r.plugin_id,
            analyst: r.analyst_id,
            severity: r.severity,
            summary: r.summary,
            detail: r.detail,
        }
    }
}

/// Signal episodes across every configured target, newest `last_at` first,
/// `limit` (default 50) clamped to 1..=1000 by the store.
///
/// Only configured targets are asked for, so a removed target's episodes,
/// which stay stored until pruned, are never listed. Like the per-target
/// read, a separate read from `/api/status`: a signal is never a verdict.
pub async fn recent_signals(
    State(state): State<AppState>,
    Query(q): Query<SignalsQuery>,
) -> Result<Json<Vec<SignalEntry>>, (StatusCode, String)> {
    // Copy the ids out so the config lock is not held across the store read.
    let ids: Vec<TargetId> = state
        .targets
        .read()
        .await
        .iter()
        .map(|t| t.id.clone())
        .collect();
    let rows = state
        .store
        .recent_signals(&ids, q.limit.unwrap_or(50))
        .await
        .map_err(|e| store_error_response("/api/signals", &e))?;

    Ok(Json(rows.into_iter().map(SignalEntry::from).collect()))
}

/// Each analyst's learning status for one target, sorted by plugin then
/// analyst: learning with progress, ready, not applicable with the missing
/// inputs, or disabled with why.
///
/// A target that is not configured is a 404, not an empty list, so a
/// caller can tell "no such target" from "no analysts".
pub async fn analysts(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let id = TargetId(id);
    if !state.targets.read().await.iter().any(|t| t.id == id) {
        return json_not_found();
    }
    Json(state.supervisor.analyst_statuses(&id)).into_response()
}
