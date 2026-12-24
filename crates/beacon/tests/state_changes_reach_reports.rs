//! Built by the real wiring, a scripted outage the scheduler confirms reaches
//! `/api/reports` as one down incident with a recovery time and downtime.
//!
//! Rationale: the fold and the endpoint each have their own tests over rows
//! seeded by hand, but only the production supervisor proves the changes the
//! scheduler records are the ones a report reads.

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
use chrono::{SecondsFormat, Utc};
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

/// A time `offset` from now as an RFC 3339 query value, URL-encoded.
fn query_time(offset: chrono::Duration) -> String {
    (Utc::now() + offset)
        .to_rfc3339_opts(SecondsFormat::Secs, true)
        .replace(':', "%3A")
}

#[tokio::test]
async fn a_real_outage_reaches_the_reports() {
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
    // differ and the outage has a duration.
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

    let uri = format!(
        "/api/reports?from={}&to={}",
        query_time(-chrono::Duration::hours(1)),
        query_time(chrono::Duration::minutes(1)),
    );
    let reported = |body: &Value| {
        body["targets"].as_array().is_some_and(|targets| {
            targets
                .iter()
                .any(|t| t["name"] == "api" && t["incidents"] == 1 && !t["mttr_secs"].is_null())
        })
    };
    let mut report = Value::Null;
    for _ in 0..500 {
        report = test_get(&app, &uri).await.json();
        if reported(&report) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    supervisor.shutdown().await;

    assert!(
        reported(&report),
        "the confirmed outage and its recovery reach the report: {report}"
    );
    let target = report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "api")
        .unwrap();
    assert_eq!(target["down_incidents"], 1, "its worst was down: {report}");
    assert!(
        target["down_secs"].as_i64().unwrap() > 0,
        "the outage is downtime: {report}"
    );
    let line = target["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["plugin"] == "trace" && m["metric"] == "uptime")
        .unwrap_or_else(|| panic!("the metric has a report line: {report}"));
    assert_eq!(line["incidents"], 1, "{report}");
}
