//! A configured target that is not running, because its metrics could not
//! be built, stops showing its stored state: every metric reads `unknown`,
//! not measured, with `last_reason` saying it is not running and why.
//!
//! Rationale: `/api/status` joined the published targets with the stored
//! rows and had no idea whether a task ran, so a target whose build failed
//! at start kept showing yesterday's `up`. The supervisor is the one that
//! knows whether an older task of the target still runs, so it keeps the
//! list, and a target whose rebuild failed while its old tasks still run
//! is probed and keeps its real rows.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use beacon_core::api::test_support::{test_get, test_router_with_supervisor};
use beacon_core::domain::{
    HealthState, Outcome, ProbeResult, Target, TargetId, TargetKey, TargetState,
};
use beacon_core::plugin::{Metric, Plugin};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, NotRunning, Supervisor};
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric, TwoMetricPlugin};
use chrono::Utc;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const REASON: &str = "could not prepare web-vitals/uptime for target api: bad setting";

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TwoMetricPlugin)]
}

fn named(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t
}

/// An Up probe and an Up state for `target`'s `uptime`, an hour old.
async fn seed(store: &Arc<dyn Store>, target: &str) {
    let key = TargetKey::new(TargetId(target.into()), "web-vitals", "uptime");
    let at = Utc::now() - chrono::Duration::hours(1);
    store
        .record(&ProbeResult {
            key: key.clone(),
            at,
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(42)),
            samples: vec![("latency_ms".into(), 42.0)],
        })
        .await
        .unwrap();
    let mut s = TargetState::unknown(at);
    s.state = HealthState::Up;
    store.save_state(&key, &s).await.unwrap();
}

/// Fails the build of the target named in `failing`, with the message a
/// plugin's `prepare` gives through the factory; else one scripted metric
/// that probes once an hour, so the seeded rows stay as seeded but for
/// its first probe.
fn factory(failing: Arc<Mutex<Option<String>>>) -> MetricFactory {
    Arc::new(move |t: &Target| {
        if failing.lock().unwrap().as_deref() == Some(t.name.as_str()) {
            return Err(format!(
                "could not prepare web-vitals/uptime for target {}: bad setting",
                t.name
            ));
        }
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let m: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
        Ok(vec![(key, m, Duration::from_secs(3600))])
    })
}

struct Rig {
    store: Arc<dyn Store>,
    supervisor: Arc<Supervisor>,
    failing: Arc<Mutex<Option<String>>>,
}

fn rig(failing: Option<&str>) -> Rig {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let failing = Arc::new(Mutex::new(failing.map(str::to_string)));
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        vec![],
        factory(Arc::clone(&failing)),
        CancellationToken::new(),
    ));
    Rig {
        store,
        supervisor,
        failing,
    }
}

async fn status(rig: &Rig, targets: Vec<Target>) -> Value {
    let app = test_router_with_supervisor(
        Arc::clone(&rig.store),
        targets,
        plugins(),
        Arc::clone(&rig.supervisor),
    );
    let res = test_get(&app, "/api/status").await;
    assert_eq!(res.status(), 200);
    res.json()
}

fn metrics_of<'a>(body: &'a Value, name: &str) -> &'a Vec<Value> {
    body.as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("{name} not listed: {body}"))["metrics"]
        .as_array()
        .unwrap()
}

#[tokio::test]
async fn a_target_that_failed_to_build_reads_unknown_with_the_reason() {
    let rig = rig(Some("api"));
    seed(&rig.store, "api").await;
    let report = rig.supervisor.apply(vec![named("api")]).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");

    let body = status(&rig, vec![named("api")]).await;
    let metrics = metrics_of(&body, "api");

    assert_eq!(metrics.len(), 2, "uptime and tls are both listed: {body}");
    for m in metrics {
        assert_eq!(m["state"], "unknown", "{m}");
        // The lead's ruling A: "unmeasured" so the unchanged overview shows
        // the reason; never a probe time BEACON did not take.
        assert_eq!(m["last_outcome"], "unmeasured", "{m}");
        for field in [
            "since",
            "last_probe_at",
            "last_latency_ms",
            "beacon_fault_since",
        ] {
            assert_eq!(m[field], Value::Null, "{field} of {m}");
        }
        assert_eq!(m["samples"], json!({}), "{m}");
        assert_eq!(m["last_reason"], format!("not running: {REASON}"), "{m}");
    }
    assert_eq!(
        metrics[1]["declared_samples"][0]["name"], "days_remaining",
        "declared samples are as before: {body}"
    );
    rig.supervisor.shutdown().await;
}

// Positive control: passes before the fix too.
#[tokio::test]
async fn a_running_target_beside_it_reads_its_stored_row() {
    let rig = rig(Some("api"));
    seed(&rig.store, "web").await;
    rig.supervisor.apply(vec![named("api"), named("web")]).await;

    let body = status(&rig, vec![named("api"), named("web")]).await;
    let uptime = &metrics_of(&body, "web")[0];

    assert_eq!(uptime["state"], "up", "{uptime}");
    assert_ne!(uptime["last_probe_at"], Value::Null, "{uptime}");
    assert_eq!(uptime["last_reason"], Value::Null, "{uptime}");
    rig.supervisor.shutdown().await;
}

// Positive control (Review Focus 3): passes before the fix too.
#[tokio::test]
async fn a_running_target_whose_rebuild_failed_keeps_its_real_state() {
    let rig = rig(None);
    seed(&rig.store, "api").await;
    assert!(rig
        .supervisor
        .apply(vec![named("api")])
        .await
        .failed
        .is_empty());

    *rig.failing.lock().unwrap() = Some("api".into());
    let report = rig.supervisor.apply(vec![named("api")]).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");

    assert!(rig.supervisor.not_running().await.is_empty());
    let body = status(&rig, vec![named("api")]).await;
    let uptime = &metrics_of(&body, "api")[0];
    assert_eq!(uptime["state"], "up", "{uptime}");
    assert_ne!(uptime["last_probe_at"], Value::Null, "{uptime}");
    assert_eq!(uptime["last_reason"], Value::Null, "{uptime}");
    rig.supervisor.shutdown().await;
}

#[tokio::test]
async fn the_supervisor_lists_what_it_could_not_start() {
    let rig = rig(Some("api"));
    rig.supervisor.apply(vec![named("api"), named("web")]).await;

    assert_eq!(
        rig.supervisor.not_running().await,
        vec![NotRunning {
            id: TargetId("api".into()),
            name: "api".into(),
            reason: REASON.into(),
        }]
    );
    rig.supervisor.shutdown().await;
}

// Review Focus 4. A positive control at its test commit, where the list
// is always empty.
#[tokio::test]
async fn the_list_empties_when_the_target_builds_or_goes() {
    let rig = rig(Some("api"));
    rig.supervisor.apply(vec![named("api")]).await;
    *rig.failing.lock().unwrap() = None;
    rig.supervisor.apply(vec![named("api")]).await;
    assert!(
        rig.supervisor.not_running().await.is_empty(),
        "a target that now builds is still listed"
    );

    rig.supervisor.shutdown().await;

    let rig = self::rig(Some("api"));
    rig.supervisor.apply(vec![named("api")]).await;
    rig.supervisor.apply(vec![]).await;
    assert!(
        rig.supervisor.not_running().await.is_empty(),
        "a deleted target is still listed"
    );
}
