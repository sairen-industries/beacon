//! A metric that does not apply to a target is neither probed nor shown,
//! through the production wiring, and a reload that changes the target's
//! scheme starts or stops it.
//!
//! Rationale (row 1.3): the scheduler and `/api/status` must use one
//! predicate, or the dashboard shows a badge for a metric nothing probes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};
use beacon_daemon::wiring::build_supervisor;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

struct WebLikePlugin;

impl Plugin for WebLikePlugin {
    fn id(&self) -> &str {
        "web-vitals"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }])),
            Arc::new(
                ScriptedMetric::new(vec![Outcome::Up { status: 0 }])
                    .with_id("tls")
                    .https_only(),
            ),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

fn target(name: &str, url: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.address = beacon_core::domain::Address::Url(url.parse().unwrap());
    t
}

async fn probed(store: &Arc<dyn Store>, name: &str, metric: &str) -> bool {
    let key = TargetKey::new(TargetId(name.into()), "web-vitals", metric);
    !store.history(&key, 1, None).await.unwrap().is_empty()
}

fn metric_names(status: &Value, name: &str) -> Vec<String> {
    let t = status
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap();
    t["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["metric"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn tls_is_scheduled_and_shown_only_for_https_targets_and_follows_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("a.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebLikePlugin)];
    let plain = target("plain", "http://example.com/");
    let secure = target("secure", "https://example.com/");

    let supervisor = build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    let report = supervisor.apply(vec![plain.clone(), secure.clone()]).await;
    assert!(report.failed.is_empty(), "{report:?}");

    // ScriptedMetric's 30s interval still probes immediately on spawn.
    for _ in 0..100 {
        if probed(&store, "secure", "tls").await && probed(&store, "plain", "uptime").await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        probed(&store, "secure", "tls").await,
        "an https target is probed for TLS"
    );
    assert!(
        !probed(&store, "plain", "tls").await,
        "a plain-http target is never probed for TLS"
    );

    let app = test_router_with(
        Arc::clone(&store),
        vec![plain.clone(), secure.clone()],
        plugins.clone(),
        None,
    );
    let status: Value = test_get(&app, "/api/status").await.json();
    assert_eq!(metric_names(&status, "plain"), vec!["uptime"]);
    assert_eq!(metric_names(&status, "secure"), vec!["uptime", "tls"]);
    let history = test_get(
        &app,
        "/api/targets/plain/history?plugin=web-vitals&metric=tls",
    )
    .await;
    assert_eq!(history.status(), 404);

    // Reload: plain becomes https, secure becomes http.
    let flipped_plain = target("plain", "https://example.com/");
    let flipped_secure = target("secure", "http://example.com/");
    let report = supervisor
        .apply(vec![flipped_plain.clone(), flipped_secure.clone()])
        .await;
    assert!(report.failed.is_empty(), "{report:?}");
    for _ in 0..100 {
        if probed(&store, "plain", "tls").await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        probed(&store, "plain", "tls").await,
        "a target edited to https starts its TLS task"
    );

    let app = test_router_with(
        Arc::clone(&store),
        vec![flipped_plain, flipped_secure],
        plugins,
        None,
    );
    let status: Value = test_get(&app, "/api/status").await.json();
    assert_eq!(metric_names(&status, "plain"), vec!["uptime", "tls"]);
    assert_eq!(
        metric_names(&status, "secure"),
        vec!["uptime"],
        "a target edited to http drops TLS from status"
    );

    let _ = supervisor.apply(vec![]).await;
}
