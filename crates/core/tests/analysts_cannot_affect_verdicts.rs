//! A broken analyst must not be able to harm monitoring.
//!
//! Rationale: the traits make it impossible for an analyst to *return* a
//! verdict, but a panicking or hanging analyst could still stall the probe
//! pipeline and delay a real alert. That is the same customer-visible failure
//! by a different route, so it gets its own test.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Outcome, ProbeResult, Signal, TargetId, TargetKey};
use beacon_core::intelligence::AnalystRunner;
use beacon_core::plugin::Analyst;
use beacon_core::status_board::AnalystStatusBoard;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::Utc;

struct PanickingAnalyst;

#[async_trait]
impl Analyst for PanickingAnalyst {
    fn id(&self) -> &str {
        "panicker"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        panic!("this analyst is broken");
    }
}

struct HangingAnalyst;

#[async_trait]
impl Analyst for HangingAnalyst {
    fn id(&self) -> &str {
        "hanger"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        vec![]
    }
}

fn probe() -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(TargetId("example".into()), "web-vitals", "uptime"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(50)),
        samples: vec![("latency_ms".into(), 50.0)],
    }
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn a_panicking_analyst_does_not_take_down_the_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
    let mut runner = AnalystRunner::new(
        "test",
        TargetId("example".into()),
        Box::new(PanickingAnalyst),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
    );

    // Must return normally, not unwind into the caller.
    runner.feed(&probe()).await;

    // And the probe pipeline is unaffected: recording still works.
    store.record(&probe()).await.unwrap();
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn a_hanging_analyst_does_not_delay_the_probe_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
    let mut runner = AnalystRunner::new(
        "test",
        TargetId("example".into()),
        Box::new(HangingAnalyst),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
    );

    let start = std::time::Instant::now();
    runner.feed(&probe()).await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "feed blocked for {:?}; a hung model must never stall monitoring",
        start.elapsed()
    );
}
