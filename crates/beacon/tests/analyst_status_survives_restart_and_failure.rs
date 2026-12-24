//! Through the real wiring: an analyst's saved progress is what /analysts
//! shows right after a restart, and a crashed or inapplicable analyst says
//! so instead of going silent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::test_get;
use beacon_core::api::test_support::test_router_with_supervisor;
use beacon_core::domain::{AnalystStatus, Outcome, Signal, Target, TargetId};
use beacon_core::plugin::{Analyst, Checkpoint, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

struct Emits(&'static str, Sample, bool);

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
    /// `self.2`: applies only to https targets.
    fn applies_to(&self, t: &Target) -> bool {
        !self.2 || t.url().is_some_and(|u| u.scheme() == "https")
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![(self.1.name.into(), 1.0)],
        }
    }
}

#[derive(Default)]
struct Counter {
    seen: u64,
}

#[async_trait]
impl Analyst for Counter {
    fn id(&self) -> &str {
        "counter"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        vec![]
    }
    fn checkpoint(&self, _t: &TargetId) -> Option<Checkpoint> {
        Some(Checkpoint {
            format: 1,
            bytes: self.seen.to_string().into_bytes(),
        })
    }
    fn restore(&mut self, _t: &TargetId, cp: &Checkpoint) -> Result<(), String> {
        self.seen = std::str::from_utf8(&cp.bytes)
            .map_err(|e| e.to_string())?
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())?;
        Ok(())
    }
    fn steps(&self, _t: &TargetId) -> u64 {
        self.seen
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        AnalystStatus::Learning {
            seen: self.seen,
            needed: 1_000_000,
        }
    }
}

struct Crasher;

#[async_trait]
impl Analyst for Crasher {
    fn id(&self) -> &str {
        "crasher"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        panic!("model bug")
    }
}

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

struct StatusPlugin;

impl Plugin for StatusPlugin {
    fn id(&self) -> &str {
        "status"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(Emits("a", Sample::count("x"), false)),
            Arc::new(Emits("c", Sample::count("z"), true)),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![
            Box::new(Counter::default()),
            Box::new(Crasher),
            Box::new(NeedsZ),
        ]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "status".into(),
            nav_label: "Status".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

fn http_target() -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url("http://127.0.0.1:9/".parse().unwrap());
    t
}

async fn statuses(store: &Arc<dyn Store>, s: &Arc<beacon_core::supervisor::Supervisor>) -> Value {
    let app = test_router_with_supervisor(
        Arc::clone(store),
        vec![http_target()],
        vec![Arc::new(StatusPlugin)],
        Arc::clone(s),
    );
    test_get(&app, "/api/targets/api/analysts").await.json()
}

fn entry<'a>(body: &'a Value, id: &str) -> &'a Value {
    body.as_array()
        .unwrap()
        .iter()
        .find(|e| e["analyst"] == id)
        .unwrap_or(&Value::Null)
}

#[tokio::test]
async fn saved_progress_is_what_the_api_shows_right_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(StatusPlugin)];

    let before = {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let s = Arc::new(build_supervisor(
            Arc::clone(&store),
            vec![],
            plugins.clone(),
            CancellationToken::new(),
        ));
        s.apply(vec![http_target()]).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let seen = entry(&statuses(&store, &s).await, "counter")["status"]["seen"]
            .as_u64()
            .unwrap();
        s.shutdown().await; // hosts save on stop
        seen
    };
    assert!(before > 0);

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let s = Arc::new(build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins,
        CancellationToken::new(),
    ));
    s.apply(vec![http_target()]).await;
    // The first status published after the restart, not a later one.
    let mut first = None;
    for _ in 0..200 {
        let body = statuses(&store, &s).await;
        if let Some(seen) = entry(&body, "counter")["status"]["seen"].as_u64() {
            first = Some(seen);
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    s.shutdown().await;
    assert!(
        first.unwrap() >= before,
        "restored progress {first:?} must be at least the saved {before}"
    );
}

#[tokio::test]
async fn a_crashed_or_inapplicable_analyst_says_so_through_the_api() {
    let store: Arc<dyn Store> =
        Arc::new(SqliteStore::open(&tempfile::tempdir().unwrap().keep().join("s.db")).unwrap());
    let s = Arc::new(build_supervisor(
        Arc::clone(&store),
        vec![],
        vec![Arc::new(StatusPlugin)],
        CancellationToken::new(),
    ));
    s.apply(vec![http_target()]).await;
    let mut body = Value::Null;
    for _ in 0..200 {
        body = statuses(&store, &s).await;
        if entry(&body, "crasher")["status"]["state"] == "disabled" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    s.shutdown().await;
    assert_eq!(
        entry(&body, "crasher")["status"],
        serde_json::json!({"state": "disabled", "reason": "panicked"}),
        "{body}"
    );
    assert_eq!(
        entry(&body, "needs-z")["status"],
        serde_json::json!({"state": "not_applicable", "missing": ["z"]}),
        "{body}"
    );
}
