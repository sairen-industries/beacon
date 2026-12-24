//! Report reads: `/api/reports?from&to`.
//!
//! Rationale: a report reads the same facts as `/api/incidents` (the
//! recorded changes since `from` and each key's stored state, through the
//! shared `Facts` read) and folds them through `crate::reports`, which takes
//! its incidents and timelines from `crate::incidents`. So a month's numbers
//! always agree with the incidents and timeline BEACON shows for it, and
//! nothing is stored that could drift from them.
//!
//! The window is any `[from, to)` up to 366 days, given as RFC 3339 times.
//! The server knows no months: the browser picks a month's bounds as local
//! midnights, so a month is the operator's own, in their time zone. `to` is
//! clipped to now, since no time after now has been measured, and a window
//! that cannot be served (missing, unparseable, starting in the future,
//! empty or too long) is a 400 naming the problem.
//!
//! Time before the prune horizon is unmeasured: its changes may have been
//! pruned, and the first kept change's earlier state would otherwise read as
//! the state for the whole of an old month, outages included. So a month
//! that has aged out reads "no data" (`null` uptime, nothing measured),
//! never a clean month. The horizon is the later of now minus `[store]
//! retention` and the oldest kept probe (`Store::oldest_kept_probe`): after
//! retention is raised, the setting covers months an earlier, smaller one
//! already pruned, and only the store knows where it actually cut.
//!
//! Like `/api/incidents`, a report covers configured targets and their
//! applicable metrics only, in `/api/status` order: a removed target's rows
//! stay stored until pruned but are never reported. No plugin or metric is
//! named here; the pairs come from the registry per request.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Duration, SecondsFormat, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

use crate::api::errors::store_error_response;
use crate::api::incidents::Facts;
use crate::api::AppState;
use crate::domain::{Target, TargetKey};
use crate::plugin::applicable_metrics;
use crate::reports::{key_report, target_stats, unmeasured_before, KeyReport, Stats};

/// The longest window served: a year, leap day included.
const MAX_WINDOW_DAYS: i64 = 366;

/// Which window to report on.
#[derive(Deserialize)]
pub struct ReportQuery {
    /// Window start, RFC 3339.
    pub from: Option<String>,
    /// Window end, RFC 3339; clipped to now.
    pub to: Option<String>,
}

/// Every configured target's report over one window.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportResponse {
    /// Window start as served, RFC 3339 UTC.
    pub from: String,
    /// Window end as served (clipped to now), RFC 3339 UTC.
    pub to: String,
    /// One entry per configured target, in `/api/status` order.
    pub targets: Vec<ReportTarget>,
}

/// One target's report: its headline, then one line per metric.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportTarget {
    /// Target name, which is also its id.
    pub name: String,
    /// Percent of measured time not down; null when nothing was measured.
    pub uptime_pct: Option<f64>,
    /// Seconds measured: time any of its metrics was measured (the union of
    /// its metric lines' measured time), so one metric's unknown or fault
    /// time counts while another metric was measured.
    pub measured_secs: i64,
    /// Seconds down; two metrics down at once count once.
    pub down_secs: i64,
    /// Incidents that started in the window.
    pub incidents: u32,
    /// Of those, the ones whose worst state was down.
    pub down_incidents: u32,
    /// Mean duration of incidents that ended in the window; null if none did.
    pub mttr_secs: Option<i64>,
    /// Longest incident overlapping the window, an ongoing one measured to
    /// `to`; null if none overlapped.
    pub longest_secs: Option<i64>,
    /// One entry per applicable (plugin, metric), in `/api/status` order.
    pub metrics: Vec<ReportMetric>,
}

/// One metric's report line.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportMetric {
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// Percent of measured time not down; null when nothing was measured.
    pub uptime_pct: Option<f64>,
    /// Seconds measured: the window minus unknown, BEACON fault and pruned
    /// time.
    pub measured_secs: i64,
    /// Seconds down.
    pub down_secs: i64,
    /// Incidents that started in the window.
    pub incidents: u32,
    /// Of those, the ones whose worst state was down.
    pub down_incidents: u32,
    /// Mean duration of incidents that ended in the window; null if none did.
    pub mttr_secs: Option<i64>,
    /// Longest incident overlapping the window, an ongoing one measured to
    /// `to`; null if none overlapped.
    pub longest_secs: Option<i64>,
}

/// Every configured target's report over `[from, to)`, with one line per
/// applicable metric; `to` is clipped to now.
pub async fn reports(
    State(state): State<AppState>,
    Query(q): Query<ReportQuery>,
) -> Result<Json<ReportResponse>, (StatusCode, String)> {
    let now = Utc::now().trunc_subsecs(0);
    let (from, to) = window(q.from.as_deref(), q.to.as_deref(), now)?;
    let kept_since = kept_since(&state, "/api/reports", now).await?;
    let facts = Facts::read(&state, "/api/reports", from).await?;
    let targets = state.targets.read().await;

    let targets = targets
        .iter()
        .map(|target| {
            let keys = target_keys(&state, target, &facts, kept_since, from, to);
            ReportTarget::new(target.name.clone(), target_stats(&keys, from, to), keys)
        })
        .collect();

    Ok(Json(ReportResponse {
        from: from.to_rfc3339_opts(SecondsFormat::Secs, true),
        to: to.to_rfc3339_opts(SecondsFormat::Secs, true),
        targets,
    }))
}

/// The prune horizon at `now`: the later of `now` minus `[store]
/// retention` and the oldest kept probe. Before it a change may have been
/// deleted, so that time is unmeasured. Shared with
/// `/api/targets/{id}/uptime`, so the two count the same time as pruned.
pub(crate) async fn kept_since(
    state: &AppState,
    endpoint: &str,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, (StatusCode, String)> {
    // A retention too wide to represent keeps everything, as `Store::prune`
    // does.
    let retained = Duration::from_std(state.retention)
        .ok()
        .and_then(|keep| now.checked_sub_signed(keep))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    // A prune under an earlier, smaller retention cut later than that; its
    // cut is at or before the oldest probe it kept, since it spares none.
    let cut = state
        .store
        .oldest_kept_probe()
        .await
        .map_err(|e| store_error_response(endpoint, &e))?;
    Ok(cut.map_or(retained, |cut| cut.max(retained)))
}

/// One target's per-key reports over `[from, to]`, one per applicable
/// (plugin, metric) in `/api/status` order, with the time before
/// `kept_since` unmeasured. The one fold of a target that
/// `/api/targets/{id}/uptime` shares, so the two always agree.
pub(super) fn target_keys(
    state: &AppState,
    target: &Target,
    facts: &Facts,
    kept_since: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<KeyReport> {
    applicable_metrics(&state.plugins, target)
        .into_iter()
        .map(|(plugin, metric)| {
            let key = TargetKey::new(target.id.clone(), plugin, metric.id());
            let report = key_report(&key, facts.rows(&key), facts.now.get(&key), from, to);
            unmeasured_before(report, kept_since, from, to)
        })
        .collect()
}

/// The window `[from, to]` to serve, in whole seconds with `to` clipped to
/// `now`, or a 400 naming what is wrong with it.
fn window(
    from: Option<&str>,
    to: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), (StatusCode, String)> {
    let bad = |message: String| (StatusCode::BAD_REQUEST, message);
    let from = parse("from", from).map_err(bad)?;
    let to = parse("to", to).map_err(bad)?;
    let now = now.trunc_subsecs(0);

    if from > now {
        return Err(bad(format!(
            "`from` ({}) is in the future",
            from.to_rfc3339_opts(SecondsFormat::Secs, true)
        )));
    }
    let to = to.min(now);
    if from >= to {
        return Err(bad(
            "`from` must be before `to` (`to` is clipped to now)".to_string()
        ));
    }
    if to - from > Duration::days(MAX_WINDOW_DAYS) {
        return Err(bad(format!(
            "the window is over {MAX_WINDOW_DAYS} days; ask for a shorter one"
        )));
    }
    Ok((from, to))
}

/// One query value as a UTC time in whole seconds, or a readable message.
fn parse(name: &str, value: Option<&str>) -> Result<DateTime<Utc>, String> {
    let value = value.ok_or_else(|| {
        format!("`{name}` is missing: give an RFC 3339 time, such as 2026-09-01T00:00:00Z")
    })?;
    DateTime::parse_from_rfc3339(value)
        .map(|t| t.with_timezone(&Utc).trunc_subsecs(0))
        .map_err(|_| format!("`{name}` ({value}) is not an RFC 3339 time"))
}

impl ReportTarget {
    fn new(name: String, stats: Stats, keys: Vec<KeyReport>) -> Self {
        let Stats {
            measured_secs,
            down_secs,
            uptime_pct,
            incidents,
            down_incidents,
            mttr_secs,
            longest_secs,
        } = stats;
        Self {
            name,
            uptime_pct,
            measured_secs,
            down_secs,
            incidents,
            down_incidents,
            mttr_secs,
            longest_secs,
            metrics: keys.into_iter().map(ReportMetric::from).collect(),
        }
    }
}

impl From<KeyReport> for ReportMetric {
    fn from(report: KeyReport) -> Self {
        let KeyReport { key, stats, .. } = report;
        let Stats {
            measured_secs,
            down_secs,
            uptime_pct,
            incidents,
            down_incidents,
            mttr_secs,
            longest_secs,
        } = stats;
        Self {
            plugin: key.plugin,
            metric: key.metric,
            uptime_pct,
            measured_secs,
            down_secs,
            incidents,
            down_incidents,
            mttr_secs,
            longest_secs,
        }
    }
}
