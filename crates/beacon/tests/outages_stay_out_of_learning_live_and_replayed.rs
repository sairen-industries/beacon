//! Built by the real wiring, a target's outage and its settling period never
//! reach its analyst, and `beacon replay` over the same database excludes
//! exactly the same probes.
//!
//! Rationale (slice 20, Task 5): the window's per-task tests drive the
//! analyst host and replay by hand. Only the production supervisor proves
//! that it tells each host which metrics are availability metrics, and only
//! replaying the file the live daemon wrote proves both sides agree.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::HostConfig;
use beacon_core::domain::{DownReason, Outcome, Signal, Target, TargetId};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::replay::{replay, ReplayOptions};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use tokio_util::sync::CancellationToken;

/// The settling period the host and replay both use.
const SETTLE: Duration = Duration::from_secs(2);

/// Up ×5, Down ×3, Up ×5, one probe a second. Each probe's `latency_ms` is
/// its own: 100–104 before the outage, 9005–9007 while Down, 208–212 after.
const SCRIPT: usize = 13;

fn outcome(i: usize) -> Outcome {
    if (5..8).contains(&i) {
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        }
    } else {
        Outcome::Up { status: 200 }
    }
}

fn latency_ms(i: usize) -> f64 {
    match i {
        0..=4 => 100.0 + i as f64,
        5..=7 => 9000.0 + i as f64,
        _ => 200.0 + i as f64,
    }
}

/// How long probe `i` takes before it returns.
///
/// Replay reads probe times in whole seconds while the live host compares
/// them to the nanosecond, so a probe exactly `SETTLE` after the recovery
/// would be a coin flip on either side. Probe 8 (the recovery) returns at
/// +0.2 s and probe 10 at +0.5 s, so probe 9 is 0.8 s after the recovery
/// (inside the window on both sides) and probe 10 is 2.3 s after it
/// (outside on both sides), whatever fraction of a second the run starts at.
fn delay(i: usize) -> Duration {
    match i {
        8 => Duration::from_millis(200),
        10 => Duration::from_millis(500),
        _ => Duration::ZERO,
    }
}

/// The availability metric `uptime`, playing `SCRIPT` and then never
/// answering again, so nothing after it is recorded.
#[derive(Default)]
struct Scripted(AtomicUsize);

#[async_trait]
impl Metric for Scripted {
    fn id(&self) -> &str {
        "uptime"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(1)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("latency_ms")] }
    }
    fn is_availability(&self) -> bool {
        true
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        let i = self.0.fetch_add(1, Ordering::SeqCst);
        if i >= SCRIPT {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(delay(i)).await;
        let ms = latency_ms(i);
        Measurement {
            outcome: outcome(i),
            latency: Some(Duration::from_millis(ms as u64)),
            samples: vec![("latency_ms".into(), ms)],
        }
    }
}

/// Records every `latency_ms` it observes, and signals nothing.
struct Recording(Arc<Mutex<Vec<f64>>>);

#[async_trait]
impl Analyst for Recording {
    fn id(&self) -> &str {
        "recording"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.0.lock().unwrap().push(s[0]);
        vec![]
    }
}

struct OutagePlugin {
    metric: Arc<Scripted>,
    seen: Arc<Mutex<Vec<f64>>>,
}

impl Plugin for OutagePlugin {
    fn id(&self) -> &str {
        "outage"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::clone(&self.metric) as Arc<dyn Metric>]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(Recording(Arc::clone(&self.seen)))]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "outage".into(),
            nav_label: "Outage".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

#[tokio::test]
async fn an_outage_is_excluded_by_the_wired_host_and_by_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(OutagePlugin {
        metric: Arc::new(Scripted::default()),
        seen: Arc::clone(&seen),
    })];

    // 1-2. The wired supervisor runs the script, then stops.
    let last = latency_ms(SCRIPT - 1);
    {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let supervisor = build_supervisor(
            Arc::clone(&store),
            vec![],
            plugins.clone(),
            CancellationToken::new(),
        )
        .with_host_config(HostConfig {
            settle: SETTLE,
            ..HostConfig::default()
        });
        assert!(supervisor
            .apply(vec![beacon_core::testing::sample_target()])
            .await
            .failed
            .is_empty());
        for _ in 0..300 {
            if seen.lock().unwrap().contains(&last) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        supervisor.shutdown().await;
    }

    // 3. The analyst saw the probes before the outage and those after its
    // settling period, and nothing from the Down probes or the settling.
    let live = seen.lock().unwrap().clone();
    assert_eq!(
        live,
        vec![100.0, 101.0, 102.0, 103.0, 104.0, 210.0, 211.0, 212.0],
        "the wired host learned only outside the outage and its settling"
    );

    // 4. Replay over the same file excludes the same probes.
    let report = replay(
        &path,
        &plugins,
        &ReplayOptions {
            settle: SETTLE,
            ..ReplayOptions::default()
        },
    )
    .await
    .unwrap();
    let r = &report.targets[0].analysts[0];
    assert_eq!(r.analyst, "recording", "{r:?}");
    assert_eq!(
        r.samples,
        live.len() as u64,
        "replay learns from as many probes as the live host: {r:?}"
    );
}
