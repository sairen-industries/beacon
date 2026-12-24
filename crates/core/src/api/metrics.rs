//! `/metrics`: every applicable pair's state, latency, readings and uptime
//! in Prometheus text format.
//!
//! Rationale (row 7.4): an operator who already runs Prometheus and Grafana
//! wants BEACON's view in the same place as everything else, without
//! scraping the JSON API. `render` is a pure function over the rows the
//! store returns, so the exposition format is pinned by exact-text tests.
//! A scrape is parsed line by line and one malformed line loses all of it,
//! so every label value is escaped and every non-finite value uses the
//! only spellings Prometheus parses.

use std::collections::HashMap;
use std::fmt::Write as _;

use axum::extract::State;
use axum::response::IntoResponse;
use chrono::Utc;

use crate::api::errors::store_error_response;
use crate::api::ready::{self, Readiness};
use crate::api::AppState;
use crate::build;
use crate::domain::HealthState;
use crate::plugin::applicable_metrics;
use crate::store::{OutcomeCounts, StatusRow, UptimeRow};

/// Prometheus text exposition format 0.0.4.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// One applicable (target, plugin, metric) pair and what the store holds
/// for it; `None` when nothing is stored yet.
pub struct Pair<'a> {
    pub target: &'a str,
    pub plugin: &'a str,
    pub metric: &'a str,
    pub status: Option<&'a StatusRow>,
    pub uptime: Option<&'a UptimeRow>,
}

/// The states `beacon_target_state` reports, one series each, in order.
const STATES: [HealthState; 4] = [
    HealthState::Up,
    HealthState::Degraded,
    HealthState::Down,
    HealthState::Unknown,
];

/// Render every family, in a fixed order, with HELP and TYPE lines even
/// when a family has no series.
///
/// Each family's series are grouped under its HELP and TYPE lines, pair by
/// pair, as the text format requires.
pub fn render(pairs: &[Pair<'_>], readiness: &Readiness, version: &str, commit: &str) -> String {
    let mut out = String::new();

    header(
        &mut out,
        "beacon_build_info",
        "BEACON's version and the commit it was built from.",
    );
    line(
        &mut out,
        "beacon_build_info",
        &format!(
            "version=\"{}\",commit=\"{}\"",
            escape(version),
            escape(commit)
        ),
        "1",
    );

    header(
        &mut out,
        "beacon_ready",
        "1 when /api/ready would answer 200, else 0.",
    );
    let ready = u8::from(readiness.is_ready());
    let _ = writeln!(out, "beacon_ready {ready}");

    header(
        &mut out,
        "beacon_tasks_stopped",
        "Probe tasks that have exited and wait for a respawn.",
    );
    if let Some(tasks) = readiness.tasks {
        let _ = writeln!(out, "beacon_tasks_stopped {}", tasks.stopped);
    }

    header(
        &mut out,
        "beacon_target_state",
        "1 for the pair's current confirmed state, 0 for the others.",
    );
    for p in pairs {
        let current = p.status.map_or(HealthState::Unknown, |r| r.state);
        for state in STATES {
            line(
                &mut out,
                "beacon_target_state",
                &format!("{},state=\"{}\"", labels(p), state.tag()),
                if state == current { "1" } else { "0" },
            );
        }
    }

    header(
        &mut out,
        "beacon_target_state_since_seconds",
        "When the pair entered its current state, as Unix time.",
    );
    for p in pairs {
        if let Some(row) = p.status {
            line(
                &mut out,
                "beacon_target_state_since_seconds",
                &labels(p),
                &row.entered().timestamp().to_string(),
            );
        }
    }

    header(
        &mut out,
        "beacon_probe_last_timestamp_seconds",
        "When the pair was last probed, as Unix time.",
    );
    for p in pairs {
        if let Some(at) = p.status.and_then(|r| r.last_probe_at) {
            line(
                &mut out,
                "beacon_probe_last_timestamp_seconds",
                &labels(p),
                &at.timestamp().to_string(),
            );
        }
    }

    header(
        &mut out,
        "beacon_probe_latency_seconds",
        "The latest probe's round-trip latency.",
    );
    for p in pairs {
        if let Some(ms) = p.status.and_then(|r| r.last_latency_ms) {
            line(
                &mut out,
                "beacon_probe_latency_seconds",
                &labels(p),
                &value(ms as f64 / 1000.0),
            );
        }
    }

    header(
        &mut out,
        "beacon_probe_sample",
        "Each named reading of the latest probe.",
    );
    for p in pairs {
        for (name, v) in p.status.map_or(&[][..], |r| &r.last_samples[..]) {
            line(
                &mut out,
                "beacon_probe_sample",
                &format!("{},sample=\"{}\"", labels(p), escape(name)),
                &value(*v),
            );
        }
    }

    header(
        &mut out,
        "beacon_fault_open",
        "1 while BEACON cannot measure the pair (its own fault, not the site's).",
    );
    for p in pairs {
        let open = p.status.is_some_and(|r| r.fault_since.is_some());
        line(
            &mut out,
            "beacon_fault_open",
            &labels(p),
            if open { "1" } else { "0" },
        );
    }

    header(
        &mut out,
        "beacon_uptime_ratio",
        "Share of counted probes that were up or degraded; absent when none were counted.",
    );
    for p in pairs {
        let Some(row) = p.uptime else { continue };
        for (window, counts) in [("24h", row.day), ("7d", row.week), ("30d", row.month)] {
            if let Some(ratio) = uptime_ratio(counts) {
                line(
                    &mut out,
                    "beacon_uptime_ratio",
                    &format!("{},window=\"{window}\"", labels(p)),
                    &value(ratio),
                );
            }
        }
    }

    out
}

/// `(up + degraded) / (up + degraded + down)`, `None` when nothing was
/// counted: the same definition as `/api/uptime`'s `UptimeWindow`, so an
/// all-unmeasured window is absent, never 0.
fn uptime_ratio(c: OutcomeCounts) -> Option<f64> {
    let up = c.up + c.degraded;
    let counted = up + c.down;
    (counted > 0).then(|| up as f64 / counted as f64)
}

/// A family's HELP and TYPE lines. Every family is a gauge.
fn header(out: &mut String, name: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} gauge");
}

/// One sample line with its labels.
fn line(out: &mut String, name: &str, labels: &str, value: &str) {
    let _ = writeln!(out, "{name}{{{labels}}} {value}");
}

/// The pair's `target`, `plugin` and `metric` labels, escaped.
fn labels(p: &Pair<'_>) -> String {
    format!(
        "target=\"{}\",plugin=\"{}\",metric=\"{}\"",
        escape(p.target),
        escape(p.plugin),
        escape(p.metric)
    )
}

/// A label value escaped for the text format: backslash first, so the
/// backslashes the other two add are not doubled.
fn escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// A sample value. Rust prints infinity as `inf`, which Prometheus rejects;
/// `NaN`, `+Inf` and `-Inf` are the spellings it parses.
fn value(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v == f64::INFINITY {
        "+Inf".to_string()
    } else if v == f64::NEG_INFINITY {
        "-Inf".to_string()
    } else {
        format!("{v}")
    }
}

/// `GET /metrics`.
///
/// Pairs are built exactly as `/api/status` builds them: configured
/// targets in config order, each applicable (plugin, metric) in registry
/// order, rows looked up by key. A stored row for an unconfigured target or
/// an inapplicable metric is never rendered.
pub async fn metrics(State(state): State<AppState>) -> axum::response::Response {
    let rows = match state.store.status().await {
        Ok(rows) => rows,
        Err(e) => return store_error_response("/metrics", &e).into_response(),
    };
    let uptime = match state.store.uptime(Utc::now()).await {
        Ok(uptime) => uptime,
        Err(e) => return store_error_response("/metrics", &e).into_response(),
    };
    let readiness = ready::check(&state).await;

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
    let uptime_by_key: HashMap<(&str, &str, &str), &UptimeRow> = uptime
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

    let targets = state.targets.read().await;
    let applicable: Vec<_> = targets
        .iter()
        .map(|t| (t, applicable_metrics(&state.plugins, t)))
        .collect();
    let pairs: Vec<Pair<'_>> = applicable
        .iter()
        .flat_map(|(t, metrics)| {
            metrics.iter().map(|(plugin, metric)| {
                let key = (t.id.0.as_str(), plugin.as_str(), metric.id());
                Pair {
                    target: t.name.as_str(),
                    plugin: plugin.as_str(),
                    metric: metric.id(),
                    status: by_key.get(&key).copied(),
                    uptime: uptime_by_key.get(&key).copied(),
                }
            })
        })
        .collect();

    let body = render(&pairs, &readiness, build::VERSION, build::COMMIT);
    ([(axum::http::header::CONTENT_TYPE, CONTENT_TYPE)], body).into_response()
}
