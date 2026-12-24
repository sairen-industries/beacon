//! Built by the real plugin and scheduled by the real wiring, perf and
//! headers make one request per cycle between them, and both metrics'
//! samples reach /api/status.
//!
//! Rationale (row 2.5): the sharing is only real if the production plugin
//! hands both metrics the same Fetcher. A plugin that built one per metric
//! would pass every unit test and double the load on a customer's site.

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
async fn perf_and_headers_share_one_request_and_both_reach_the_api() {
    let server = TestServer::start(|_| ok(&["X-Content-Type-Options: nosniff"], "x")).await;
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("share.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];

    // An http target with an IP host: tls and dns do not apply, so the only
    // requests are uptime's own (reqwest, once at spawn) and the one fetch
    // perf and headers share.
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
    let mut status = Value::Null;
    for _ in 0..200 {
        status = test_get(&app, "/api/status").await.json();
        let probed = |m: &str| {
            status[0]["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["metric"] == m && !e["last_probe_at"].is_null())
        };
        if probed("uptime") && probed("perf") && probed("headers") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let entry = |m: &str| {
        status[0]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["metric"] == m)
            .cloned()
            .unwrap()
    };
    assert!(entry("perf")["samples"]["ttfb_ms"].is_number(), "{status}");
    assert_eq!(entry("headers")["samples"]["nosniff"], 1.0, "{status}");

    assert_eq!(
        server.requests(),
        2,
        "uptime's own request plus one fetch shared by perf and headers"
    );
    let _ = supervisor.apply(vec![]).await;
}
