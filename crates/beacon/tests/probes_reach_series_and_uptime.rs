//! Probes scheduled by the real wiring reach the series and uptime
//! endpoints the dashboard reads.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_real_uptime_probe_reaches_series_and_uptime() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
    let mut target = beacon_core::testing::sample_target();
    target.address = beacon_core::domain::Address::Url(server.url("/"));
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

    let mut series = Value::Null;
    let mut uptime = Value::Null;
    for _ in 0..200 {
        series = test_get(
            &app,
            "/api/targets/api/series?plugin=web-vitals&metric=uptime&sample=latency_ms&range=24h",
        )
        .await
        .json();
        uptime = test_get(&app, "/api/uptime").await.json();
        let counted = uptime
            .as_array()
            .and_then(|a| a.iter().find(|e| e["metric"] == "uptime"))
            .map(|e| e["windows"]["24h"]["counted"].as_u64().unwrap_or(0))
            .unwrap_or(0);
        if series["points"].as_array().is_some_and(|p| !p.is_empty()) && counted > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    supervisor.shutdown().await;
    assert!(
        series["points"][0]["count"].as_u64().unwrap_or(0) >= 1,
        "{series}"
    );
    let up = uptime
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["metric"] == "uptime")
        .unwrap()
        .clone();
    assert_eq!(up["windows"]["24h"]["pct"], 100.0, "{up}");
}
