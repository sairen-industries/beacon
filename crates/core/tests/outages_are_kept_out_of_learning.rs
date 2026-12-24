//! A target's outages, and the settling period after them, never reach its
//! analysts.
//!
//! Rationale (slice 20): an analyst that learns from an outage shifts its
//! idea of normal toward it. The live analyst host keeps one exclusion
//! window per target, skips every probe inside it, and starts the bus
//! afresh after it, so no reading from inside the window is carried
//! forward and the first step after it is not one long step.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::{AnalystHost, AnalystSlot, HostConfig};
use beacon_core::domain::{DownReason, Outcome, ProbeResult, Signal, TargetId, TargetKey};
use beacon_core::plugin::Analyst;
use beacon_core::status_board::AnalystStatusBoard;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use chrono::{DateTime, TimeZone, Utc};
use tokio_util::sync::CancellationToken;

/// Every `(samples, dt)` an analyst observed, in order.
type Log = Arc<Mutex<Vec<(Vec<f64>, Duration)>>>;

/// Records every vector it observes and the `dt` it was given.
struct RecordingAnalyst {
    inputs: &'static [&'static str],
    log: Log,
}

#[async_trait]
impl Analyst for RecordingAnalyst {
    fn id(&self) -> &str {
        "recorder"
    }
    fn inputs(&self) -> &[&str] {
        self.inputs
    }
    async fn observe(&mut self, _t: &TargetId, samples: &[f64], dt: Duration) -> Vec<Signal> {
        self.log.lock().unwrap().push((samples.to_vec(), dt));
        vec![]
    }
}

fn target() -> TargetId {
    TargetId("t".into())
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap()
}

fn at(secs: i64) -> DateTime<Utc> {
    t0() + chrono::Duration::seconds(secs)
}

/// An uptime probe that came back Up with `latency_ms`.
fn up(latency_ms: f64, secs: i64) -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(target(), "web-vitals", "uptime"),
        at: at(secs),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(latency_ms as u64)),
        samples: vec![("latency_ms".into(), latency_ms)],
    }
}

/// An uptime probe that came back Down, with no sample.
fn down(secs: i64) -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(target(), "web-vitals", "uptime"),
        at: at(secs),
        outcome: Outcome::Down {
            reason: DownReason::ConnectTimeout,
        },
        latency: None,
        samples: vec![],
    }
}

/// A perf probe (not an availability metric) that measured `ttfb_ms`.
fn perf(ttfb_ms: f64, secs: i64) -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(target(), "web-vitals", "perf"),
        at: at(secs),
        outcome: Outcome::Up { status: 200 },
        latency: None,
        samples: vec![("ttfb_ms".into(), ttfb_ms)],
    }
}

fn uptime_is_availability() -> BTreeSet<(String, String)> {
    BTreeSet::from([("web-vitals".to_string(), "uptime".to_string())])
}

/// A host running one `RecordingAnalyst` with a 60 s settling period.
fn host(
    inputs: &'static [&'static str],
    availability: BTreeSet<(String, String)>,
) -> (AnalystHost, Log) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let host = AnalystHost::spawn(
        target(),
        vec![AnalystSlot::Run {
            plugin_id: "test".into(),
            analyst: Box::new(RecordingAnalyst {
                inputs,
                log: Arc::clone(&log),
            }),
        }],
        availability,
        store,
        AnalystStatusBoard::default(),
        HostConfig {
            settle: Duration::from_secs(60),
            ..HostConfig::default()
        },
        &CancellationToken::new(),
    );
    (host, log)
}

/// Wait until the analyst has observed a vector containing `last`. The
/// host handles results in queue order, so every earlier result has been
/// handled by then.
async fn wait_for(log: &Log, last: f64) -> Vec<(Vec<f64>, Duration)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let seen = log.lock().unwrap().clone();
        if seen.iter().any(|(v, _)| v.contains(&last)) {
            return seen;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the analyst never observed {last}; it saw {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Up at t0, Down at +30 s, recovered at +60 s (settles until +120 s),
/// still settling at +90 s, learned again at +130 s.
fn outage() -> Vec<ProbeResult> {
    vec![
        up(100.0, 0),
        down(30),
        up(900.0, 60),
        up(950.0, 90),
        up(110.0, 130),
    ]
}

#[tokio::test]
async fn samples_inside_an_outage_and_its_settling_never_reach_the_analyst() {
    let (host, log) = host(&["latency_ms"], uptime_is_availability());
    for r in outage() {
        host.feed().offer(&r);
    }
    let seen = wait_for(&log, 110.0).await;
    host.stop().await;
    let values: Vec<f64> = seen.iter().map(|(v, _)| v[0]).collect();
    assert_eq!(
        values,
        vec![100.0, 110.0],
        "the recovery at +60 s and the settling probe at +90 s are inside the window"
    );
}

#[tokio::test]
async fn the_first_step_after_a_window_is_not_one_long_step() {
    let (host, log) = host(&["latency_ms"], uptime_is_availability());
    for r in outage() {
        host.feed().offer(&r);
    }
    let seen = wait_for(&log, 110.0).await;
    host.stop().await;
    assert!(seen.len() >= 2, "expected two observations, saw {seen:?}");
    assert_eq!(
        seen[1].1,
        Duration::ZERO,
        "the step after the window starts afresh, not 130 s since the last learned probe"
    );
}

#[tokio::test]
async fn no_outage_value_is_carried_into_a_later_emission() {
    let (host, log) = host(&["latency_ms", "ttfb_ms"], uptime_is_availability());
    for r in [
        up(100.0, 0),
        perf(50.0, 1),
        down(30),
        // Inside the window: perf succeeds, but the target is out.
        perf(999.0, 40),
        up(900.0, 60),
        // After the settle: the bus starts afresh, so it waits for both.
        up(110.0, 130),
        perf(55.0, 140),
    ] {
        host.feed().offer(&r);
    }
    let seen = wait_for(&log, 55.0).await;
    host.stop().await;
    let vectors: Vec<Vec<f64>> = seen.iter().map(|(v, _)| v.clone()).collect();
    for inside in [999.0, 900.0] {
        assert!(
            !vectors.iter().any(|v| v.contains(&inside)),
            "{inside} was read inside the window and must never be emitted; saw {vectors:?}"
        );
    }
    assert_eq!(vectors, vec![vec![100.0, 50.0], vec![110.0, 55.0]]);
}

/// Positive control: with no availability metric declared, nothing opens a
/// window and every sample is learned, the outage's included.
#[tokio::test]
async fn with_no_availability_metric_everything_is_learned() {
    let (host, log) = host(&["latency_ms"], BTreeSet::new());
    for r in outage() {
        host.feed().offer(&r);
    }
    let seen = wait_for(&log, 110.0).await;
    host.stop().await;
    let values: Vec<f64> = seen.iter().map(|(v, _)| v[0]).collect();
    assert_eq!(values, vec![100.0, 900.0, 950.0, 110.0]);
}

/// An edit that takes away an availability metric while it is failing
/// must not hold the window open for good: nothing would ever report that
/// metric's recovery, and the target's analysts would never learn again.
/// The window settles from the edit instead.
#[tokio::test]
async fn a_metric_removed_while_failing_does_not_hold_the_window_open() {
    let port = ("network".to_string(), "port".to_string());
    let both: BTreeSet<(String, String)> = uptime_is_availability()
        .into_iter()
        .chain([port.clone()])
        .collect();
    let (host, log) = host(&["latency_ms"], both);
    let now = Utc::now();
    let uptime_at = |latency_ms: f64, secs: i64| ProbeResult {
        at: now + chrono::Duration::seconds(secs),
        ..up(latency_ms, 0)
    };

    host.feed().offer(&uptime_at(100.0, -60));
    wait_for(&log, 100.0).await;
    host.feed().offer(&ProbeResult {
        key: TargetKey::new(target(), &port.0, &port.1),
        at: now - chrono::Duration::seconds(30),
        outcome: Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
        latency: None,
        samples: vec![],
    });
    // Results and edits travel on separate channels; let the Down land
    // before the edit that removes its metric.
    tokio::time::sleep(Duration::from_millis(200)).await;
    host.reconfigure(
        vec![AnalystSlot::Run {
            plugin_id: "test".into(),
            // Same id as the running one, which is kept with its log.
            analyst: Box::new(RecordingAnalyst {
                inputs: &["latency_ms"],
                log: Arc::new(Mutex::new(Vec::new())),
            }),
        }],
        uptime_is_availability(),
    )
    .await;

    // Still settling: the 60 s run from the edit, not from the past.
    host.feed().offer(&uptime_at(105.0, 10));
    host.feed().offer(&uptime_at(110.0, 120));
    let seen = wait_for(&log, 110.0).await;
    host.stop().await;
    let values: Vec<f64> = seen.iter().map(|(v, _)| v[0]).collect();
    assert_eq!(values, vec![100.0, 110.0]);
}
