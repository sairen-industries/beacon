//! Each analyst's learning status is readable from the API: learning with
//! progress, ready, not applicable with the missing inputs, or disabled.
//!
//! Rationale (row 3.8): an empty signals list looked the same whether an
//! analyst was learning, broken or quiet.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::AnalystSlot;
use beacon_core::api::test_get;
use beacon_core::api::test_support::test_router_with_supervisor;
use beacon_core::domain::{AnalystStatus, Outcome, Signal, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Measurement, Metric, Sample};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

struct EmitsX;
#[async_trait]
impl Metric for EmitsX {
    fn id(&self) -> &str {
        "m"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(15)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("x")] }
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![("x".into(), 1.0)],
        }
    }
}

struct Learner {
    seen: u64,
}
#[async_trait]
impl Analyst for Learner {
    fn id(&self) -> &str {
        "learner"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        vec![]
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        if self.seen >= 1_000_000 {
            AnalystStatus::Ready
        } else {
            AnalystStatus::Learning {
                seen: self.seen,
                needed: 1_000_000,
            }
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

/// Observes fine, but panics whenever asked for its status.
struct StatusBomb;
#[async_trait]
impl Analyst for StatusBomb {
    fn id(&self) -> &str {
        "status-bomb"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        vec![]
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        panic!("status bug")
    }
}

fn metrics() -> MetricFactory {
    Arc::new(|t: &Target| {
        let m: Arc<dyn Metric> = Arc::new(EmitsX);
        Ok(vec![(
            TargetKey::new(t.id.clone(), "p", "m"),
            m,
            Duration::from_millis(15),
        )])
    })
}

#[tokio::test]
async fn the_api_reports_learning_disabled_and_not_applicable_analysts() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let s = Arc::new(
        Supervisor::new(
            Arc::clone(&store),
            vec![],
            metrics(),
            CancellationToken::new(),
        )
        .with_analyst_factory(Arc::new(|_t: &Target| {
            vec![
                AnalystSlot::Run {
                    plugin_id: "p".into(),
                    analyst: Box::new(Learner { seen: 0 }),
                },
                AnalystSlot::Run {
                    plugin_id: "p".into(),
                    analyst: Box::new(Crasher),
                },
                AnalystSlot::NotApplicable {
                    plugin_id: "p".into(),
                    analyst_id: "needs-y".into(),
                    missing: vec!["y".into()],
                },
            ]
        })),
    );
    s.apply(vec![sample_target()]).await;
    let app = test_router_with_supervisor(store, vec![sample_target()], vec![], Arc::clone(&s));

    let mut body = Value::Null;
    for _ in 0..200 {
        body = test_get(&app, "/api/targets/api/analysts").await.json();
        let learning_seen = body
            .as_array()
            .and_then(|a| a.iter().find(|e| e["analyst"] == "learner"))
            .map(|e| e["status"]["seen"].as_u64().unwrap_or(0))
            .unwrap_or(0);
        let crashed = body.as_array().is_some_and(|a| {
            a.iter()
                .any(|e| e["analyst"] == "crasher" && e["status"]["state"] == "disabled")
        });
        if learning_seen > 0 && crashed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    s.shutdown().await;

    let find = |id: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|e| e["analyst"] == id)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(find("learner")["status"]["state"], "learning", "{body}");
    assert!(
        find("learner")["status"]["seen"].as_u64().unwrap() > 0,
        "{body}"
    );
    assert_eq!(find("learner")["status"]["needed"], 1_000_000, "{body}");
    assert_eq!(
        find("crasher")["status"],
        json!({"state": "disabled", "reason": "panicked"}),
        "{body}"
    );
    assert_eq!(
        find("needs-y")["status"],
        json!({"state": "not_applicable", "missing": ["y"]}),
        "{body}"
    );
}

/// A panicking `status` is a third-party bug like a panicking `observe`: it
/// must show as disabled, and must not stop the target's other analysts
/// while their last published status stays frozen on the board.
#[tokio::test]
async fn a_panicking_status_disables_only_that_analyst() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let s = Arc::new(
        Supervisor::new(
            Arc::clone(&store),
            vec![],
            metrics(),
            CancellationToken::new(),
        )
        .with_analyst_factory(Arc::new(|_t: &Target| {
            vec![
                AnalystSlot::Run {
                    plugin_id: "p".into(),
                    analyst: Box::new(Learner { seen: 0 }),
                },
                AnalystSlot::Run {
                    plugin_id: "p".into(),
                    analyst: Box::new(StatusBomb),
                },
            ]
        })),
    );
    s.apply(vec![sample_target()]).await;
    let app = test_router_with_supervisor(store, vec![sample_target()], vec![], Arc::clone(&s));

    let mut body = Value::Null;
    for _ in 0..200 {
        body = test_get(&app, "/api/targets/api/analysts").await.json();
        let learning_seen = body
            .as_array()
            .and_then(|a| a.iter().find(|e| e["analyst"] == "learner"))
            .map(|e| e["status"]["seen"].as_u64().unwrap_or(0))
            .unwrap_or(0);
        let bomb_disabled = body.as_array().is_some_and(|a| {
            a.iter()
                .any(|e| e["analyst"] == "status-bomb" && e["status"]["state"] == "disabled")
        });
        if learning_seen > 2 && bomb_disabled {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    s.shutdown().await;

    let find = |id: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|e| e["analyst"] == id)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(
        find("status-bomb")["status"],
        json!({"state": "disabled", "reason": "panicked"}),
        "{body}"
    );
    assert!(
        find("learner")["status"]["seen"].as_u64().unwrap_or(0) > 2,
        "the other analyst must keep observing: {body}"
    );
}

#[tokio::test]
async fn an_unknown_target_is_404() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let s = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        metrics(),
        CancellationToken::new(),
    ));
    let app = test_router_with_supervisor(store, vec![sample_target()], vec![], s);
    let res = test_get(&app, "/api/targets/nope/analysts").await;
    assert_eq!(res.status(), 404);
}
