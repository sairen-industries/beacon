//! `replay` runs recorded history through an analyst offline and reports its
//! episode rate, how many episodes real incidents explain, and how many
//! injected faults it catches.
//!
//! Rationale (row 3.3): measure a model before trusting it, instead of
//! arguing about it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{
    AnalystStatus, Outcome, ProbeResult, Severity, Signal, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::replay::{replay, Fault, Injection, ReplayError, ReplayOptions};
use beacon_core::store::migrate::CURRENT_VERSION;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, Duration as Chrono, TimeZone, Utc};

/// Signals whenever x > 100; ready after 10 observations.
#[derive(Default)]
struct Spike {
    seen: u64,
}

#[async_trait]
impl Analyst for Spike {
    fn id(&self) -> &str {
        "spike"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        if s[0] > 100.0 {
            vec![Signal {
                analyst_id: "spike".into(),
                severity: Severity::Info,
                summary: format!("x={}", s[0]),
                detail: Some(format!("x {}, expected ~10", s[0])),
            }]
        } else {
            vec![]
        }
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        if self.seen >= 10 {
            AnalystStatus::Ready
        } else {
            AnalystStatus::Learning {
                seen: self.seen,
                needed: 10,
            }
        }
    }
}

/// Once ready (after 10 observations), signals on every observation, so
/// one episode is already open when every injected fault starts.
#[derive(Default)]
struct Chatty {
    seen: u64,
}

#[async_trait]
impl Analyst for Chatty {
    fn id(&self) -> &str {
        "chatty"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        if self.seen >= 10 {
            vec![Signal {
                analyst_id: "chatty".into(),
                severity: Severity::Info,
                summary: format!("x={}", s[0]),
                detail: None,
            }]
        } else {
            vec![]
        }
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        if self.seen >= 10 {
            AnalystStatus::Ready
        } else {
            AnalystStatus::Learning {
                seen: self.seen,
                needed: 10,
            }
        }
    }
}

/// Needs a sample the fixture never recorded.
struct NeedsZ;

#[async_trait]
impl Analyst for NeedsZ {
    fn id(&self) -> &str {
        "needs-z"
    }
    fn inputs(&self) -> &[&str] {
        &["z"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        vec![]
    }
}

struct Fixture;

#[async_trait]
impl Metric for Fixture {
    fn id(&self) -> &str {
        "m"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("x"), Sample::count("z")] }
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        unreachable!("replay never probes")
    }
}

struct TestPlugin;

impl Plugin for TestPlugin {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(Fixture)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![
            Box::new(Spike::default()),
            Box::new(NeedsZ),
            Box::new(Chatty::default()),
        ]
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

fn t(i: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000, 0).unwrap() + Chrono::seconds(30 * i)
}

/// 2,000 probes of x = 10 every 30 s. Spikes at probes 500 (while another
/// metric of the target is down: explained) and 1,200 (unexplained).
async fn fixture(path: &Path) -> SqliteStore {
    let store = SqliteStore::open(path).unwrap();
    for i in 0..2_000 {
        let x = if i == 500 || i == 1_200 { 500.0 } else { 10.0 };
        store
            .record(&ProbeResult {
                key: TargetKey::new(TargetId("shop".into()), "p", "m"),
                at: t(i),
                outcome: Outcome::Up { status: 200 },
                latency: None,
                samples: vec![("x".into(), x)],
            })
            .await
            .unwrap();
    }
    store
        .record(&ProbeResult {
            key: TargetKey::new(TargetId("shop".into()), "p", "other"),
            at: t(505),
            outcome: Outcome::Down {
                reason: beacon_core::domain::DownReason::ConnectRefused,
            },
            latency: None,
            samples: vec![],
        })
        .await
        .unwrap();
    store
}

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TestPlugin)]
}

fn all() -> ReplayOptions {
    ReplayOptions {
        target: None,
        analyst: None,
        inject: None,
        ..ReplayOptions::default()
    }
}

#[tokio::test]
async fn replay_is_deterministic_and_separates_explained_from_unexplained_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let a = replay(&path, &plugins(), &all()).await.unwrap();
    let b = replay(&path, &plugins(), &all()).await.unwrap();
    assert_eq!(a, b, "replay must be deterministic");
    assert_eq!(a.schema_version, CURRENT_VERSION);
    let spike = a.targets[0]
        .analysts
        .iter()
        .find(|r| r.analyst == "spike")
        .unwrap();
    assert_eq!(spike.samples, 2_000);
    assert_eq!(spike.warm_up_ended, Some(t(9)));
    assert_eq!(spike.episodes.len(), 2, "{spike:?}");
    assert_eq!(spike.explained, 1);
    assert_eq!(spike.false_positive_candidates.len(), 1);
    assert_eq!(spike.false_positive_candidates[0].first_at, t(1_200));
    assert_eq!(spike.false_positive_candidates[0].summary, "x=500");
    assert_eq!(
        spike.false_positive_candidates[0].detail.as_deref(),
        Some("x 500, expected ~10"),
        "an operator judges a false-positive candidate by its detail"
    );
    let days = (t(1_999) - t(0)).num_seconds() as f64 / 86_400.0;
    assert!((spike.episodes_per_day - 2.0 / days).abs() < 1e-9);
}

#[tokio::test]
async fn an_analyst_whose_inputs_were_never_recorded_is_reported_not_applicable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let r = replay(&path, &plugins(), &all()).await.unwrap();
    let z = r.targets[0]
        .analysts
        .iter()
        .find(|r| r.analyst == "needs-z")
        .unwrap();
    assert_eq!(z.not_applicable, vec!["z".to_string()]);
    assert_eq!(z.samples, 0);
}

#[tokio::test]
async fn injected_step_faults_are_detected_and_timed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let opts = ReplayOptions {
        target: Some("shop".into()),
        analyst: Some("spike".into()),
        inject: Some(Injection {
            sample: "x".into(),
            fault: Fault::Step {
                factor: 20.0,
                duration: Duration::from_secs(1_800),
            },
        }),
        ..ReplayOptions::default()
    };
    let r = replay(&path, &plugins(), &opts).await.unwrap();
    assert_eq!(
        r.targets[0].analysts.len(),
        1,
        "--analyst filters the report"
    );
    let inj = r.targets[0].analysts[0].injection.clone().unwrap();
    assert_eq!((inj.faults, inj.detected), (5, 5), "{inj:?}");
    assert_eq!(inj.detection_rate, 1.0);
    assert!(inj.median_delay_secs.unwrap() < 31.0, "{inj:?}");
}

/// The drift ramp is linear: with x = 10 and `factor` 20, the multiplier is
/// `1 + 19·e/1800`, so x crosses Spike's threshold of 100 only once
/// `e > 9/19 · 1800 ≈ 852.6 s`. Probes land every 30 s, so detection comes at
/// the first probe past that point: between 852.6 s and 882.6 s. A ramp that
/// jumped straight to `factor` would be caught within 30 s; one that stayed
/// at 1 until the hold would be caught only after 1,800 s.
#[tokio::test]
async fn injected_drift_faults_are_detected_where_the_ramp_crosses_the_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let opts = ReplayOptions {
        target: Some("shop".into()),
        analyst: Some("spike".into()),
        inject: Some(Injection {
            sample: "x".into(),
            fault: Fault::Drift {
                factor: 20.0,
                ramp: Duration::from_secs(1_800),
                hold: Duration::from_secs(600),
            },
        }),
        ..ReplayOptions::default()
    };
    let r = replay(&path, &plugins(), &opts).await.unwrap();
    let inj = r.targets[0].analysts[0].injection.clone().unwrap();
    assert_eq!((inj.faults, inj.detected), (5, 5), "{inj:?}");
    let delay = inj.median_delay_secs.unwrap();
    let crossing = 9.0 / 19.0 * 1_800.0;
    assert!(
        delay > crossing && delay <= crossing + 30.0,
        "detection must follow the linear ramp: {inj:?}"
    );
}

/// Spec section 8: a fault is detected when an episode from the analyst
/// overlaps it. An episode already open when the fault starts, and kept
/// open by signals inside the fault, overlaps it, so the fault is detected;
/// the delay runs from the fault's start to the first signal inside it.
#[tokio::test]
async fn a_fault_inside_an_episode_already_open_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let opts = ReplayOptions {
        target: Some("shop".into()),
        analyst: Some("chatty".into()),
        inject: Some(Injection {
            sample: "x".into(),
            fault: Fault::Step {
                factor: 20.0,
                duration: Duration::from_secs(1_800),
            },
        }),
        ..ReplayOptions::default()
    };
    let r = replay(&path, &plugins(), &opts).await.unwrap();
    let chatty = &r.targets[0].analysts[0];
    assert_eq!(chatty.episodes.len(), 1, "one episode spans the history");
    let inj = chatty.injection.clone().unwrap();
    assert_eq!((inj.faults, inj.detected), (5, 5), "{inj:?}");
    let delay = inj.median_delay_secs.unwrap();
    assert!((0.0..30.0).contains(&delay), "{inj:?}");
}

#[tokio::test]
async fn a_database_from_another_schema_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 3)
        .unwrap();
    let err = replay(&path, &plugins(), &all()).await.unwrap_err();
    assert!(
        matches!(
            err,
            ReplayError::SchemaVersion {
                found: 3,
                expected
            } if expected == CURRENT_VERSION
        ),
        "{err}"
    );
    assert!(
        err.to_string().contains("version 3")
            && err
                .to_string()
                .contains(&format!("version {CURRENT_VERSION}")),
        "{err}"
    );
}

#[tokio::test]
async fn an_unknown_target_or_analyst_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let mut o = all();
    o.target = Some("nope".into());
    assert!(matches!(
        replay(&path, &plugins(), &o).await,
        Err(ReplayError::UnknownTarget(_))
    ));
    let mut o = all();
    o.analyst = Some("nope".into());
    assert!(matches!(
        replay(&path, &plugins(), &o).await,
        Err(ReplayError::UnknownAnalyst(_))
    ));
}

#[tokio::test]
async fn replay_never_changes_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    drop(fixture(&path).await);
    let before = std::fs::read(&path).unwrap();
    replay(&path, &plugins(), &all()).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn a_database_the_daemon_has_open_can_be_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    let live = fixture(&path).await; // held open, WAL mode, as the daemon holds it
    let r = replay(&path, &plugins(), &all()).await.unwrap();
    assert_eq!(
        r.targets[0]
            .analysts
            .iter()
            .find(|a| a.analyst == "spike")
            .unwrap()
            .samples,
        2_000
    );
    drop(live);
}
