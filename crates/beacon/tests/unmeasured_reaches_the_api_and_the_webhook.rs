//! An unmeasured measurement reaches the API as "unmeasured" with its reason,
//! leaves the site's state and counters alone, opens exactly one BEACON fault
//! alert, and resolves it when measuring works again, through the production
//! wiring.
//!
//! Rationale: the previous slice's final review found six Criticals where a
//! producer and a consumer were each built correctly and nobody connected
//! them. This drives every link this slice added, from `Metric::probe` to the
//! webhook and `/api/status`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{HealthState, Outcome, Target, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::state::FaultChange;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, RecordingNotifier, StubPlugin};
use beacon_daemon::wiring::build_supervisor;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Measures Up until switched off, then cannot measure until switched on.
struct SwitchableMetric(Arc<AtomicBool>);

#[async_trait]
impl Metric for SwitchableMetric {
    fn id(&self) -> &str {
        "probe"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        let outcome = if self.0.load(Ordering::SeqCst) {
            Outcome::Up { status: 200 }
        } else {
            Outcome::Unmeasured {
                reason: "could not load the platform trust store".into(),
            }
        };
        Measurement {
            outcome,
            latency: None,
            samples: Vec::new(),
        }
    }
}

struct SwitchPlugin(Arc<AtomicBool>);

impl Plugin for SwitchPlugin {
    fn id(&self) -> &str {
        "switch"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(SwitchableMetric(self.0.clone()))]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// Poll until `done` holds, or fail after about four seconds.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn an_unmeasured_metric_reaches_the_api_and_opens_then_resolves_one_fault() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("e2e.db")).unwrap());
    let measuring = Arc::new(AtomicBool::new(true));
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(SwitchPlugin(measuring.clone()))];
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let target = sample_target(); // failure_threshold 3
    let key = TargetKey::new(target.id.clone(), "switch", "probe");

    let supervisor = build_supervisor(
        Arc::clone(&store),
        notifiers,
        plugins.clone(),
        CancellationToken::new(),
    );
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());
    let app = test_router_with(Arc::clone(&store), vec![target], plugins, None);

    // Confirmed Up first, so there is a real state to leave alone.
    let s = Arc::clone(&store);
    let k = key.clone();
    let mut up = false;
    for _ in 0..200 {
        up = s.load_state(&k).await.unwrap().state == HealthState::Up;
        if up {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(up, "the metric must confirm Up before being switched off");

    measuring.store(false, Ordering::SeqCst);
    let n = notifier.clone();
    eventually("a BEACON fault opening", || {
        n.sent()
            .iter()
            .any(|e| matches!(e.fault(), Some(FaultChange::Opened { .. })))
    })
    .await;

    let status: Value = test_get(&app, "/api/status").await.json();
    let m = &status[0]["metrics"][0];
    assert_eq!(m["last_outcome"], "unmeasured", "{status}");
    assert_eq!(m["last_reason"], "could not load the platform trust store");
    assert_eq!(m["state"], "up", "the site's confirmed state is untouched");
    assert!(
        m["beacon_fault_since"].is_string(),
        "the open fault is reported: {status}"
    );

    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.state, HealthState::Up);
    assert_eq!(
        state.consecutive_failures, 0,
        "unmeasured never counts as a failure"
    );
    assert!(
        notifier.sent().iter().all(|e| e.state_change().is_none()),
        "no state alert, ever"
    );
    assert_eq!(
        notifier
            .sent()
            .iter()
            .filter(|e| matches!(e.fault(), Some(FaultChange::Opened { .. })))
            .count(),
        1,
        "one opening, not one per probe"
    );

    measuring.store(true, Ordering::SeqCst);
    let n = notifier.clone();
    eventually("the fault resolving", || {
        n.sent()
            .iter()
            .any(|e| matches!(e.fault(), Some(FaultChange::Resolved { .. })))
    })
    .await;

    let _ = supervisor.apply(vec![]).await;
}
