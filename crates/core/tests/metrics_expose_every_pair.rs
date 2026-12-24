//! Proves `/metrics` exposes every applicable pair in Prometheus text format.
//!
//! Rationale (row 7.4): a scrape is parsed line by line, so one malformed
//! line (an unescaped quote in a hand-typed target name, Rust's `inf` for an
//! infinite reading) loses the whole scrape, not one series. `render` is
//! pinned by exact text; the endpoint test proves the route, the content
//! type, and that only configured, applicable pairs are listed, as
//! `/api/status` lists them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::metrics::{render, Pair, CONTENT_TYPE};
use beacon_core::api::ready::Readiness;
use beacon_core::api::test_support::test_router_with;
use beacon_core::domain::{HealthState, Outcome, ProbeResult, TargetId, TargetKey, TargetState};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{OutcomeCounts, StatusRow, Store, UptimeRow};
use beacon_core::supervisor::TaskCounts;
use beacon_core::testing::{sample_target, StubPlugin};
use chrono::{DateTime, TimeZone, Utc};
use tower::ServiceExt;

fn at(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).unwrap()
}

fn ready() -> Readiness {
    Readiness {
        status: "ready",
        store: "ok",
        tasks: Some(TaskCounts {
            running: 1,
            stopped: 0,
        }),
        targets_not_running: 0,
    }
}

fn row_with_samples(samples: Vec<(String, f64)>) -> StatusRow {
    StatusRow {
        target_id: TargetId("shop".into()),
        plugin_id: "p".into(),
        metric_id: "m".into(),
        state: HealthState::Up,
        since: at(1_700_000_000),
        last_probe_at: Some(at(1_700_000_060)),
        last_outcome: Some("up".into()),
        last_latency_ms: Some(120),
        last_samples: samples,
        last_reason: None,
        fault_since: None,
        outage_since: None,
    }
}

#[test]
fn one_probed_pair_renders_every_family() {
    let row = row_with_samples(vec![("latency_ms".into(), 120.0)]);
    let up = UptimeRow {
        key: TargetKey::new(TargetId("shop".into()), "p", "m"),
        day: OutcomeCounts {
            up: 9,
            degraded: 1,
            down: 0,
        },
        week: OutcomeCounts {
            up: 18,
            degraded: 0,
            down: 2,
        },
        month: OutcomeCounts {
            up: 0,
            degraded: 0,
            down: 0,
        },
    };
    let text = render(
        &[Pair {
            target: "shop",
            plugin: "p",
            metric: "m",
            status: Some(&row),
            uptime: Some(&up),
        }],
        &ready(),
        "0.1.0",
        "0123456789ab",
    );
    assert_eq!(text, EXPECTED);
}

const EXPECTED: &str = r#"# HELP beacon_build_info BEACON's version and the commit it was built from.
# TYPE beacon_build_info gauge
beacon_build_info{version="0.1.0",commit="0123456789ab"} 1
# HELP beacon_ready 1 when /api/ready would answer 200, else 0.
# TYPE beacon_ready gauge
beacon_ready 1
# HELP beacon_tasks_stopped Probe tasks that have exited and wait for a respawn.
# TYPE beacon_tasks_stopped gauge
beacon_tasks_stopped 0
# HELP beacon_target_state 1 for the pair's current confirmed state, 0 for the others.
# TYPE beacon_target_state gauge
beacon_target_state{target="shop",plugin="p",metric="m",state="up"} 1
beacon_target_state{target="shop",plugin="p",metric="m",state="degraded"} 0
beacon_target_state{target="shop",plugin="p",metric="m",state="down"} 0
beacon_target_state{target="shop",plugin="p",metric="m",state="unknown"} 0
# HELP beacon_target_state_since_seconds When the pair entered its current state, as Unix time.
# TYPE beacon_target_state_since_seconds gauge
beacon_target_state_since_seconds{target="shop",plugin="p",metric="m"} 1700000000
# HELP beacon_probe_last_timestamp_seconds When the pair was last probed, as Unix time.
# TYPE beacon_probe_last_timestamp_seconds gauge
beacon_probe_last_timestamp_seconds{target="shop",plugin="p",metric="m"} 1700000060
# HELP beacon_probe_latency_seconds The latest probe's round-trip latency.
# TYPE beacon_probe_latency_seconds gauge
beacon_probe_latency_seconds{target="shop",plugin="p",metric="m"} 0.12
# HELP beacon_probe_sample Each named reading of the latest probe.
# TYPE beacon_probe_sample gauge
beacon_probe_sample{target="shop",plugin="p",metric="m",sample="latency_ms"} 120
# HELP beacon_fault_open 1 while BEACON cannot measure the pair (its own fault, not the site's).
# TYPE beacon_fault_open gauge
beacon_fault_open{target="shop",plugin="p",metric="m"} 0
# HELP beacon_uptime_ratio Share of counted probes that were up or degraded; absent when none were counted.
# TYPE beacon_uptime_ratio gauge
beacon_uptime_ratio{target="shop",plugin="p",metric="m",window="24h"} 1
beacon_uptime_ratio{target="shop",plugin="p",metric="m",window="7d"} 0.9
"#;

#[test]
fn a_pair_never_probed_is_unknown() {
    let text = render(
        &[Pair {
            target: "shop",
            plugin: "p",
            metric: "m",
            status: None,
            uptime: None,
        }],
        &ready(),
        "0.1.0",
        "0123456789ab",
    );

    let labels = r#"target="shop",plugin="p",metric="m""#;
    for (state, value) in [("up", 0), ("degraded", 0), ("down", 0), ("unknown", 1)] {
        let line = format!("beacon_target_state{{{labels},state=\"{state}\"}} {value}\n");
        assert!(text.contains(&line), "missing {line:?} in:\n{text}");
    }
    let fault = format!("beacon_fault_open{{{labels}}} 0\n");
    assert!(text.contains(&fault), "missing {fault:?} in:\n{text}");
    for prefix in [
        "beacon_target_state_since_seconds{",
        "beacon_probe_",
        "beacon_uptime_ratio{",
    ] {
        assert!(
            !text.lines().any(|l| l.starts_with(prefix)),
            "a pair never probed has no {prefix} series:\n{text}"
        );
    }
}

/// The shape `^[a-z_]+(\{.*\})? \S+$`, checked by hand: the crate has no
/// regex dependency and this plan adds none.
fn is_sample_line(line: &str) -> bool {
    let Some((head, value)) = line.rsplit_once(' ') else {
        return false;
    };
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return false;
    }
    let name_end = head.find('{').unwrap_or(head.len());
    let (name, labels) = head.split_at(name_end);
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        && (labels.is_empty() || (labels.starts_with('{') && labels.ends_with('}')))
}

#[test]
fn label_values_are_escaped() {
    let name = "a\\b\"c\nd";
    let text = render(
        &[Pair {
            target: name,
            plugin: "p",
            metric: "m",
            status: None,
            uptime: None,
        }],
        &ready(),
        "0.1.0",
        "0123456789ab",
    );

    assert!(
        text.contains(r#"target="a\\b\"c\nd""#),
        "the target label must be escaped:\n{text}"
    );
    assert!(!text.is_empty(), "render produced nothing");
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        assert!(is_sample_line(line), "malformed sample line {line:?}");
    }
}

#[test]
fn non_finite_values_use_prometheus_spelling() {
    let row = row_with_samples(vec![
        ("a".into(), f64::NAN),
        ("b".into(), f64::INFINITY),
        ("c".into(), f64::NEG_INFINITY),
    ]);
    let text = render(
        &[Pair {
            target: "shop",
            plugin: "p",
            metric: "m",
            status: Some(&row),
            uptime: None,
        }],
        &ready(),
        "0.1.0",
        "0123456789ab",
    );

    let labels = r#"target="shop",plugin="p",metric="m""#;
    for (sample, spelled) in [("a", "NaN"), ("b", "+Inf"), ("c", "-Inf")] {
        let line = format!("beacon_probe_sample{{{labels},sample=\"{sample}\"}} {spelled}\n");
        assert!(text.contains(&line), "missing {line:?} in:\n{text}");
    }
}

#[test]
fn busy_supervisor_omits_tasks_stopped() {
    let busy = Readiness {
        status: "ready",
        store: "ok",
        tasks: None,
        targets_not_running: 0,
    };
    let text = render(&[], &busy, "0.1.0", "0123456789ab");

    assert!(
        !text.lines().any(|l| l.starts_with("beacon_tasks_stopped ")),
        "task counts are unknown, so no sample may be reported:\n{text}"
    );
    assert!(
        text.lines().any(|l| l == "beacon_ready 1"),
        "readiness is still reported:\n{text}"
    );
}

fn probe(target: &str) -> (TargetKey, ProbeResult) {
    let key = TargetKey::new(TargetId(target.into()), "web-vitals", "uptime");
    let result = ProbeResult {
        key: key.clone(),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(40)),
        samples: vec![("latency_ms".into(), 40.0)],
    };
    (key, result)
}

#[tokio::test]
async fn the_endpoint_lists_configured_pairs_only() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    for target in ["api", "gone"] {
        let (key, result) = probe(target);
        store.record(&result).await.unwrap();
        store
            .save_state(&key, &TargetState::unknown(Utc::now()))
            .await
            .unwrap();
    }
    let app = test_router_with(
        store,
        vec![sample_target()],
        vec![Arc::new(StubPlugin)],
        None,
    );

    let res = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert_eq!(content_type.as_deref(), Some(CONTENT_TYPE));
    assert!(
        body.contains(r#"target="api",plugin="web-vitals",metric="uptime",state="#),
        "the configured pair is listed:\n{body}"
    );
    assert!(
        !body.contains(r#"target="gone""#),
        "a stored row for an unconfigured target is never rendered:\n{body}"
    );
    let build_info = format!(
        "beacon_build_info{{version=\"{}\",commit=\"{}\"}} 1\n",
        beacon_core::build::VERSION,
        beacon_core::build::COMMIT
    );
    assert!(
        body.contains(&build_info),
        "the running build is named by version and commit:\n{body}"
    );
}
