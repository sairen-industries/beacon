//! `beacon replay` keeps a target's outages out of what an analyst learns,
//! exactly as the live analyst host does, and measures how long an
//! availability metric's samples take to come back to normal afterwards.
//!
//! Rationale (slice 20): replay is "the same path as live", so it derives
//! the same exclusion windows from the stored probe outcomes. The recoveries
//! report is the measurement the settling period is pinned from.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, ProbeResult, Signal, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::replay::{replay, ReplayOptions};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, Duration as Chrono, TimeZone, Utc};

/// One recorded probe: seconds after t0, the outcome and its samples.
type Recorded = (i64, (Outcome, Vec<(String, f64)>));

/// What the analyst observed: each vector and its `dt`.
type Seen = Arc<Mutex<Vec<(Vec<f64>, Duration)>>>;

/// Records every observation; never signals.
struct RecordingAnalyst {
    seen: Seen,
}

#[async_trait]
impl Analyst for RecordingAnalyst {
    fn id(&self) -> &str {
        "recording"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], dt: Duration) -> Vec<Signal> {
        self.seen.lock().unwrap().push((s.to_vec(), dt));
        vec![]
    }
}

/// An availability metric emitting `latency_ms`, as uptime does.
struct Up;

#[async_trait]
impl Metric for Up {
    fn id(&self) -> &str {
        "up"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("latency_ms")] }
    }
    fn is_availability(&self) -> bool {
        true
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        unreachable!("replay never probes")
    }
}

struct TestPlugin {
    seen: Seen,
}

impl Plugin for TestPlugin {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(Up)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(RecordingAnalyst {
            seen: Arc::clone(&self.seen),
        })]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "p".into(),
            nav_label: "P".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

fn plugins(seen: &Seen) -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TestPlugin {
        seen: Arc::clone(seen),
    })]
}

fn t0() -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000, 0).unwrap()
}

fn up(latency: f64) -> (Outcome, Vec<(String, f64)>) {
    (
        Outcome::Up { status: 200 },
        vec![("latency_ms".into(), latency)],
    )
}

fn down() -> (Outcome, Vec<(String, f64)>) {
    (
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
        vec![],
    )
}

/// Record `probes` of `("p", "up")` on target `shop`, each `secs` after t0.
async fn fixture(path: &Path, probes: &[Recorded]) {
    let store = SqliteStore::open(path).unwrap();
    for (secs, (outcome, samples)) in probes {
        store
            .record(&ProbeResult {
                key: TargetKey::new(TargetId("shop".into()), "p", "up"),
                at: t0() + Chrono::seconds(*secs),
                outcome: outcome.clone(),
                latency: None,
                samples: samples.clone(),
            })
            .await
            .unwrap();
    }
}

fn options(exclusion: bool) -> ReplayOptions {
    ReplayOptions {
        exclusion,
        settle: Duration::from_secs(60),
        ..ReplayOptions::default()
    }
}

/// Task 3's first history: Up 100 ms, Down, Up 900 and 950 inside the
/// settle, then Up 110 ms after it.
fn outage_history() -> Vec<Recorded> {
    vec![
        (0, up(100.0)),
        (30, down()),
        (60, up(900.0)),
        (90, up(950.0)),
        (130, up(110.0)),
    ]
}

#[tokio::test]
async fn replay_learns_nothing_inside_an_outage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    fixture(&path, &outage_history()).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(true))
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.samples, 2, "only the probes outside the window: {a:?}");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(vec![100.0], Duration::ZERO), (vec![110.0], Duration::ZERO)],
        "the step after the window is not one 130 s step"
    );
}

/// Positive control: with `exclusion` off, replay is as before this task.
/// Here every probe carries a sample, the Down one included, so the
/// analyst observes every probe.
#[tokio::test]
async fn no_exclusion_replays_everything_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut history = outage_history();
    history[1].1 .1 = vec![("latency_ms".into(), 5_000.0)];
    fixture(&path, &history).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(false))
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.samples, history.len() as u64, "{a:?}");
}

#[tokio::test]
async fn recoveries_measure_how_long_latency_takes_to_return() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut history: Vec<Recorded> = (0..50).map(|i| (30 * i, up(100.0))).collect();
    history.push((1_500, down()));
    for (k, latency) in [900.0, 600.0, 100.0, 100.0, 100.0].into_iter().enumerate() {
        history.push((1_530 + 30 * k as i64, up(latency)));
    }
    fixture(&path, &history).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(true))
        .await
        .unwrap();

    assert_eq!(report.recoveries.len(), 1, "{:?}", report.recoveries);
    let r = &report.recoveries[0];
    assert_eq!(r.target, "shop");
    assert_eq!(r.plugin, "p");
    assert_eq!(r.metric, "up");
    assert_eq!(r.sample, "latency_ms");
    assert_eq!(r.recovered_at, t0() + Chrono::seconds(1_530));
    assert_eq!(r.back_to_normal_after, Some(Duration::from_secs(60)));
}

/// A recovery measured against fewer than `RECOVERY_MIN_BASELINE` learned
/// values has no normal worth the name, so it is reported unmeasured, even
/// when the samples come straight back.
#[tokio::test]
async fn a_recovery_with_too_little_history_is_unmeasured() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut history: Vec<Recorded> = (0..5).map(|i| (30 * i, up(100.0))).collect();
    history.push((150, down()));
    for k in 0..3 {
        history.push((180 + 30 * k, up(100.0)));
    }
    fixture(&path, &history).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(true))
        .await
        .unwrap();

    assert_eq!(report.recoveries.len(), 1, "{:?}", report.recoveries);
    let r = &report.recoveries[0];
    assert_eq!(r.recovered_at, t0() + Chrono::seconds(180));
    assert_eq!(r.back_to_normal_after, None, "{r:?}");
}

/// A recovery the next outage cuts short never came back, so it is
/// unmeasured; the recovery after that outage is measured on its own.
#[tokio::test]
async fn a_recovery_cut_short_by_the_next_outage_is_unmeasured() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut history: Vec<Recorded> = (0..50).map(|i| (30 * i, up(100.0))).collect();
    history.push((1_500, down()));
    history.push((1_530, up(900.0)));
    history.push((1_560, down()));
    for k in 0..3 {
        history.push((1_590 + 30 * k, up(100.0)));
    }
    fixture(&path, &history).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(true))
        .await
        .unwrap();

    assert_eq!(report.recoveries.len(), 2, "{:?}", report.recoveries);
    let (first, second) = (&report.recoveries[0], &report.recoveries[1]);
    assert_eq!(first.recovered_at, t0() + Chrono::seconds(1_530));
    assert_eq!(first.back_to_normal_after, None, "{first:?}");
    assert_eq!(second.recovered_at, t0() + Chrono::seconds(1_590));
    assert_eq!(
        second.back_to_normal_after,
        Some(Duration::ZERO),
        "{second:?}"
    );
}

/// A recovery still above normal when the history ends never came back,
/// so it is reported, unmeasured, rather than dropped.
#[tokio::test]
async fn a_recovery_that_never_returns_before_the_history_ends_is_unmeasured() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let mut history: Vec<Recorded> = (0..50).map(|i| (30 * i, up(100.0))).collect();
    history.push((1_500, down()));
    for k in 0..3 {
        history.push((1_530 + 30 * k, up(900.0)));
    }
    fixture(&path, &history).await;
    let seen: Seen = Arc::default();

    let report = replay(&path, &plugins(&seen), &options(true))
        .await
        .unwrap();

    assert_eq!(report.recoveries.len(), 1, "{:?}", report.recoveries);
    let r = &report.recoveries[0];
    assert_eq!(r.recovered_at, t0() + Chrono::seconds(1_530));
    assert_eq!(r.back_to_normal_after, None, "{r:?}");
}
