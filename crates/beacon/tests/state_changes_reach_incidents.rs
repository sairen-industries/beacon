//! Built by the real wiring, a scripted outage the scheduler confirms reaches
//! `/api/incidents` as one closed incident and `/api/timeline` as a down
//! segment.
//!
//! Rationale: the store, the fold and the endpoints each have their own
//! tests, but only the production supervisor proves the scheduler actually
//! records the changes those endpoints read.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{DownReason, Outcome};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::ScriptedMetric;
use beacon_daemon::wiring::build_supervisor;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// One plugin holding one scripted metric, shared so every `metrics()` call
/// hands out the same script.
struct TracePlugin(Arc<ScriptedMetric>);

impl Plugin for TracePlugin {
    fn id(&self) -> &str {
        "trace"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::clone(&self.0) as Arc<dyn Metric>]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![]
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

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

#[tokio::test]
async fn a_real_outage_reaches_incidents_and_the_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let metric = Arc::new(ScriptedMetric::new(vec![
        up(),
        down(),
        down(),
        down(),
        up(),
        up(),
    ]));
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin(metric))];

    let mut target = beacon_core::testing::sample_target();
    target.failure_threshold = 3;
    target.recovery_threshold = 2;
    // The confirmed Up comes two probes after the confirmed Down, so a
    // 700 ms interval puts them 1.4 s apart: the stored whole-second times
    // differ and the down segment has a width.
    let interval: BTreeMap<String, String> =
        BTreeMap::from([("interval".to_string(), "700ms".to_string())]);
    target
        .settings
        .entry("trace".to_string())
        .or_default()
        .insert(
            "uptime".to_string(),
            toml::Value::try_from(interval).unwrap(),
        );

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

    let closed = |body: &Value| {
        body.as_array().is_some_and(|a| {
            a.iter()
                .any(|i| i["kind"] == "incident" && !i["ended_at"].is_null())
        })
    };
    let mut incidents = Value::Null;
    for _ in 0..500 {
        incidents = test_get(&app, "/api/incidents?range=24h").await.json();
        if closed(&incidents) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let timeline: Value = test_get(&app, "/api/timeline?range=24h").await.json();
    supervisor.shutdown().await;

    let list = incidents.as_array().unwrap();
    assert_eq!(list.len(), 1, "one outage, one incident: {incidents}");
    let incident = &list[0];
    assert_eq!(incident["kind"], "incident", "{incidents}");
    assert_eq!(incident["target"], "api", "{incidents}");
    assert_eq!(incident["plugin"], "trace", "{incidents}");
    assert_eq!(incident["metric"], "uptime", "{incidents}");
    assert_eq!(incident["worst"], "down", "{incidents}");
    assert!(
        !incident["ended_at"].is_null(),
        "the recovery closed it: {incidents}"
    );

    let metric = timeline["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "api")
        .and_then(|t| {
            t["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["plugin"] == "trace" && m["metric"] == "uptime")
        })
        .unwrap_or_else(|| panic!("the metric has a timeline: {timeline}"));
    assert!(
        metric["segments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["state"] == "down"),
        "the outage shows as a down segment: {timeline}"
    );
}
