//! Built by the real wiring, an analyst's signal reaches the dashboard-wide
//! `/api/signals` feed, carrying the target it is about.
//!
//! Rationale: the feed's own tests record signals by hand. Only the
//! production supervisor proves an analyst's output, stored by its runner,
//! is what the home page's feed reads.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, Severity, Signal, Target, TargetId};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

struct Emits(&'static str, Sample, f64);

#[async_trait]
impl Metric for Emits {
    fn id(&self) -> &str {
        self.0
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        std::slice::from_ref(&self.1)
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![(self.1.name.into(), self.2)],
        }
    }
}

struct Pair;

#[async_trait]
impl Analyst for Pair {
    fn id(&self) -> &str {
        "pair"
    }
    fn inputs(&self) -> &[&str] {
        &["x", "y"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        vec![Signal {
            analyst_id: "pair".into(),
            severity: Severity::Info,
            summary: format!("x={} y={}", s[0], s[1]),
            detail: None,
        }]
    }
}

struct TracePlugin;

impl Plugin for TracePlugin {
    fn id(&self) -> &str {
        "trace"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(Emits("a", Sample::count("x"), 1.0)),
            Arc::new(Emits("b", Sample::count("y"), 2.0)),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(Pair)]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "trace".into(),
            nav_label: "Trace".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

#[tokio::test]
async fn an_analysts_signal_reaches_the_feed() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin)];
    let target = beacon_core::testing::sample_target();
    let supervisor = build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());

    let app = test_router_with(Arc::clone(&store), vec![target], plugins, None);
    let mut body = Value::Null;
    for _ in 0..200 {
        body = test_get(&app, "/api/signals").await.json();
        if body
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e["summary"] == "x=1 y=2"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    supervisor.shutdown().await;

    let entry = body
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["summary"] == "x=1 y=2")
        .unwrap_or_else(|| panic!("the analyst's signal reached the feed: {body}"));
    assert_eq!(entry["target"], "api", "{body}");
    assert_eq!(entry["plugin"], "trace", "{body}");
    assert_eq!(entry["analyst"], "pair", "{body}");
}
