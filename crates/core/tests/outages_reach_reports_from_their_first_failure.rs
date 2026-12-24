//! Trace: an outage reaches Reports and a target's uptime from its first
//! failed probe, not from the probe that confirmed it.
//!
//! Rationale (row 12.6): the scheduler back-dates a change to Down to the
//! first probe of its run (`streak_since`), and `/api/reports` and
//! `/api/targets/{id}/uptime` fold the stored changes. This drives the real
//! supervisor over a real store and reads both endpoints, so a break at any
//! step (the back-dating, the stored time, the fold) shows. Before this
//! slice the probes before the confirmation counted as up: with a failure
//! threshold of 5 at 1 s, about 4 s of a 10 s window, at least 30 %.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use beacon_core::api::test_get;
use beacon_core::api::test_support::test_router_with_supervisor;
use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};
use chrono::{SecondsFormat, SubsecRound, Utc};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// How often both checks probe.
const TICK: Duration = Duration::from_secs(1);

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

/// A plugin "p" declaring the two checks, `ok` then `bad`, so Reports and
/// the uptime endpoint fold both for the target.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(ScriptedMetric::new(vec![up()]).with_id("ok")),
            Arc::new(ScriptedMetric::new(vec![down()]).with_id("bad")),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// `ok`, always Up, and `bad`, always Down, both ticking every second.
fn metrics() -> MetricFactory {
    Arc::new(|t: &Target| {
        let ok: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![up()]).with_id("ok"));
        let bad: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![down()]).with_id("bad"));
        Ok(vec![
            (TargetKey::new(t.id.clone(), "p", "ok"), ok, TICK),
            (TargetKey::new(t.id.clone(), "p", "bad"), bad, TICK),
        ])
    })
}

fn target() -> Target {
    let mut t = sample_target();
    t.interval = TICK;
    t.failure_threshold = 5;
    t
}

#[tokio::test]
async fn an_outage_is_timed_from_its_first_failure_through_reports_and_target_uptime() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
    let cancel = CancellationToken::new();
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        metrics(),
        cancel.clone(),
    ));

    let start = Utc::now().trunc_subsecs(0);
    let started = Instant::now();
    supervisor.apply(vec![target()]).await;

    // Until `bad` is confirmed Down and at least 10 s have passed since its
    // first probe.
    let bad = TargetKey::new(target().id, "p", "bad");
    loop {
        let confirmed = store.load_state(&bad).await.unwrap().state == HealthState::Down;
        if confirmed && started.elapsed() >= Duration::from_secs(10) {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "`bad` was not confirmed Down within 20 s"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let app = test_router_with_supervisor(
        Arc::clone(&store),
        vec![target()],
        vec![Arc::new(P)],
        Arc::clone(&supervisor),
    );

    let now = Utc::now();
    let path = format!(
        "/api/reports?from={}&to={}",
        start.to_rfc3339_opts(SecondsFormat::Secs, true),
        now.to_rfc3339_opts(SecondsFormat::Secs, true)
    );
    let res = test_get(&app, &path).await;
    assert_eq!(res.status(), StatusCode::OK);
    let report: Value = res.json();
    let row = &report["targets"][0];
    assert_eq!(row["name"], "api");
    let reported = row["uptime_pct"]
        .as_f64()
        .unwrap_or_else(|| panic!("the report measured nothing: {row}"));
    // Only the store's whole-second rounding remains, at most 1 s of ~10 s.
    // Timed from the confirmation it would be at least 30 %. Stored change
    // times are whole seconds, so never tighten this bound.
    assert!(
        reported < 15.0,
        "the outage's first probes counted as up: uptime {reported} % ({row})"
    );

    let res = test_get(&app, "/api/targets/api/uptime").await;
    assert_eq!(res.status(), StatusCode::OK);
    let uptime: Value = res.json();
    let day = uptime["windows"]["24h"]["pct"]
        .as_f64()
        .unwrap_or_else(|| panic!("the target's 24h uptime measured nothing: {uptime}"));
    assert!(
        (day - reported).abs() <= 0.5,
        "the target's 24h uptime {day} % disagrees with Reports' {reported} %"
    );

    cancel.cancel();
}
