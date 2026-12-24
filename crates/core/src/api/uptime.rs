//! A target's time-based uptime by window: `/api/targets/{id}/uptime`.
//!
//! Rationale (spec section 5, row 12.5): the target page's header reads
//! the target's uptime, and it must agree with the Reports page for the
//! same window. So each window `[now − w, now]` is folded exactly as
//! `/api/reports` folds one target: the same recorded changes and stored
//! state (`Facts`), the same per-key fold of its applicable metrics
//! (`reports::target_keys`), the same prune horizon (`reports::kept_since`)
//! and the same target roll-up (`core::reports::target_stats`). A target is
//! up while none of its checks is Down; Degraded counts as up. Nothing
//! measured is `null`, never 0 % or 100 %.
//!
//! This is time-based, unlike `/api/uptime`, which counts one check's
//! probes: a check down for an hour between two probes is down for the
//! hour. The windows are the chart ranges (`status::range_bucket`), in one
//! table, so every window is always served.
//!
//! An unknown target is the JSON 404, so a caller can tell "no such
//! target" from "no data".

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, SubsecRound, Utc};
use serde::Serialize;

use crate::api::errors::json_not_found;
use crate::api::incidents::Facts;
use crate::api::reports::{kept_since, target_keys};
use crate::api::AppState;
use crate::reports::target_stats;

/// The windows served, named and sized as the chart ranges
/// (`status::range_bucket`).
const WINDOWS: [(&str, Duration); 3] = [
    ("24h", Duration::hours(24)),
    ("7d", Duration::days(7)),
    ("30d", Duration::days(30)),
];

/// The endpoint, for store error logs.
const ENDPOINT: &str = "/api/targets/{id}/uptime";

/// A target's uptime over the last 24 hours, 7 days and 30 days.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TargetUptime {
    /// Keyed "24h", "7d" and "30d".
    pub windows: BTreeMap<String, UptimeSpan>,
}

/// One window's roll-up, as `/api/reports` gives it for the same window.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UptimeSpan {
    /// Percentage of measured time the target had no check Down; null when
    /// nothing was measured.
    pub pct: Option<f64>,
    /// Seconds any of its checks was measured.
    pub measured_secs: i64,
    /// Seconds any of its checks was Down; two at once count once.
    pub down_secs: i64,
}

/// GET /api/targets/{id}/uptime: 404 (`json_not_found`) for an unknown
/// target.
pub async fn target_uptime(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match fold(&state, &id).await {
        Ok(Some(uptime)) => Json(uptime).into_response(),
        Ok(None) => json_not_found(),
        Err(err) => err.into_response(),
    }
}

/// The target's windows, `None` when no target has the id.
async fn fold(state: &AppState, id: &str) -> Result<Option<TargetUptime>, (StatusCode, String)> {
    let Some(target) = state
        .targets
        .read()
        .await
        .iter()
        .find(|t| t.id.0 == id)
        .cloned()
    else {
        return Ok(None);
    };

    let now = Utc::now().trunc_subsecs(0);
    let kept_since = kept_since(state, ENDPOINT, now).await?;
    let mut windows = BTreeMap::new();
    for (name, span) in WINDOWS {
        let (from, to) = (now - span, now);
        let facts = Facts::read(state, ENDPOINT, from).await?;
        let keys = target_keys(state, &target, &facts, kept_since, from, to);
        let stats = target_stats(&keys, from, to);
        windows.insert(
            name.to_string(),
            UptimeSpan {
                pct: stats.uptime_pct,
                measured_secs: stats.measured_secs,
                down_secs: stats.down_secs,
            },
        );
    }
    Ok(Some(TargetUptime { windows }))
}
