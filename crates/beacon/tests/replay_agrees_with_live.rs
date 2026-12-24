//! A history recorded by the live daemon replays to the same episodes the
//! live daemon stored.
//!
//! Rationale (row 3.3): replay is only a measurement of the live analyst if
//! it uses the same bus, the same plugin analysts and the same episode rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Outcome, Severity, Signal, Target, TargetId};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::replay::{replay, ReplayOptions};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use tokio_util::sync::CancellationToken;

/// Emits x = 1, 2, 3, … one per probe.
#[derive(Default)]
struct Counting(AtomicU64);

#[async_trait]
impl Metric for Counting {
    fn id(&self) -> &str {
        "m"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("x")] }
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        let x = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![("x".into(), x as f64)],
        }
    }
}

/// Signals only for x in 3..=5, so live and replay see exactly three.
struct Window;

#[async_trait]
impl Analyst for Window {
    fn id(&self) -> &str {
        "window"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        if (3.0..=5.0).contains(&s[0]) {
            vec![Signal {
                analyst_id: "window".into(),
                severity: Severity::Info,
                summary: format!("x={}", s[0]),
                detail: None,
            }]
        } else {
            vec![]
        }
    }
}

struct ReplayPlugin(Arc<Counting>);

impl Plugin for ReplayPlugin {
    fn id(&self) -> &str {
        "rp"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::clone(&self.0) as Arc<dyn Metric>]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(Window)]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "rp".into(),
            nav_label: "RP".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

#[tokio::test]
async fn replaying_a_live_history_gives_the_live_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(ReplayPlugin(Arc::new(Counting::default())))];
    let live = {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let s = build_supervisor(
            Arc::clone(&store),
            vec![],
            plugins.clone(),
            CancellationToken::new(),
        );
        s.apply(vec![beacon_core::testing::sample_target()]).await;
        let mut rows = Vec::new();
        for _ in 0..200 {
            rows = store.signals(&TargetId("api".into()), 10).await.unwrap();
            if rows.first().is_some_and(|r| r.count == 3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        s.shutdown().await;
        rows
    };
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].count, 3);

    let report = replay(
        &path,
        &plugins,
        &ReplayOptions {
            target: None,
            analyst: None,
            inject: None,
            ..ReplayOptions::default()
        },
    )
    .await
    .unwrap();
    let r = &report.targets[0].analysts[0];
    assert_eq!(r.episodes.len(), live.len(), "{r:?}");
    assert_eq!(r.episodes[0].count, live[0].count);
    assert_eq!(r.episodes[0].summary, live[0].summary);
    assert_eq!(
        r.episodes[0].first_at.timestamp(),
        live[0].first_at.timestamp()
    );
}
