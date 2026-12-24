//! Mandatory test 5: an analyst that returns garbage, panics or hangs
//! cannot change a `HealthState`, block a probe, or delay an alert.
//!
//! Rationale: the `Analyst` trait already makes it impossible to *return* a
//! verdict (see `src/intelligence/baseline.rs`'s module doc), but a
//! panicking or hanging implementation could still stall the pipeline that
//! feeds it, which is the same customer-visible failure -- a delayed or
//! missing alert -- by a different route. `AnalystRunner` in
//! `beacon_core::intelligence` is the isolation mechanism (`catch_unwind`
//! plus a bounded await); this test proves it actually isolates a
//! misbehaving analyst, using the same two failure shapes
//! `crates/core/tests/analysts_cannot_affect_verdicts.rs` proves for the
//! core in general. A copied plugin should keep a version of this test for
//! its own analyst, since a future change to that analyst (or to this
//! isolation mechanism) is exactly what would silently regress here.

#![allow(clippy::unwrap_used)]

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
        "broken-panicker"
    }
    fn inputs(&self) -> &[&str] {
        &["connect_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        panic!("this analyst is broken");
    }
}

struct HangingAnalyst;

#[async_trait]
impl Analyst for HangingAnalyst {
    fn id(&self) -> &str {
        "broken-hanger"
    }
    fn inputs(&self) -> &[&str] {
        &["connect_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        vec![]
    }
}

fn probe() -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(TargetId("t".into()), "template", "example"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 0 },
        latency: Some(Duration::from_millis(50)),
        samples: vec![("connect_ms".into(), 50.0)],
    }
}

#[tokio::test]
async fn a_panicking_analyst_does_not_take_down_the_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
    let mut runner = AnalystRunner::new(
        "test",
        TargetId("t".into()),
        Box::new(PanickingAnalyst),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
    );

    // Must return normally, not unwind into the caller -- the assertion is
    // that this call returns at all, proving the isolation held.
    runner.feed(&probe()).await;

    // And the probe pipeline is unaffected: recording still works, and the
    // recorded outcome is untouched by the analyst that just panicked.
    store.record(&probe()).await.unwrap();
    let state = store.load_state(&probe().key).await.unwrap();
    assert_ne!(
        state.state,
        beacon_core::domain::HealthState::Down,
        "a panicking analyst must not be able to influence HealthState"
    );
}

#[tokio::test]
async fn a_hanging_analyst_does_not_delay_the_probe_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
    let mut runner = AnalystRunner::new(
        "test",
        TargetId("t".into()),
        Box::new(HangingAnalyst),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
    );

    let start = std::time::Instant::now();
    runner.feed(&probe()).await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "feed blocked for {:?}; a hung analyst must never stall monitoring or delay an alert",
        start.elapsed()
    );
}
