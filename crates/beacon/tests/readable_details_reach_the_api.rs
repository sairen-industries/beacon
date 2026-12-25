//! A sample's unit and label, a setting's default and a core key's `null`
//! removal reach the API through the production wiring.
//!
//! Rationale: each piece is tested on its own (a plugin's `samples()` and
//! manifest, `SampleView`, the target PUT's three-way fields). These traces
//! prove they meet where the dashboard reads them: a real host target's
//! memory metric reports its declared samples with units and labels in
//! `/api/status`; the real plugins' manifests carry defaults a person can
//! type back in; and a PUT that sends `null` for `timeout` and `port`
//! removes both from `beacon.toml`, so the reloaded target runs on the
//! `[defaults]` timeout.
//!
//! The exporter is a loopback `TestServer` serving the real-shaped
//! node_exporter fixture `host_resources_reach_the_api.rs` serves.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, test_get, test_router_with, AppState};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, DefaultsSection};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use beacon_plugin_host::test_server::{prom, TestServer};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// node_exporter 1.12.1 on Linux with the systemd collector.
const NODE: &str = include_str!("../../plugin-host/tests/fixtures/node_linux_systemd.prom");

/// The host target's name in every test.
const HOST: &str = "db";

/// Poll attempts at 50 ms apart: ten seconds, far above a 300 ms tick.
const ATTEMPTS: usize = 200;

/// The configured plugins, built as the binary builds them, over `store`.
fn plugins(store: &Arc<dyn Store>) -> Vec<Arc<dyn Plugin>> {
    load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(store), chrono::Utc::now())),
            proxmox: None,
        },
    )
    .unwrap()
}

/// A SQLite store in `dir`.
fn store(dir: &tempfile::TempDir) -> Arc<dyn Store> {
    Arc::new(SqliteStore::open(&dir.path().join("r.db")).unwrap())
}

/// `db`'s entry in a `/api/status` answer.
fn entry(status: &Value) -> &Value {
    status
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == HOST)
        .unwrap_or_else(|| panic!("no {HOST} in /api/status: {status}"))
}

/// `db`'s host `memory` metric in a `/api/status` answer.
fn memory(status: &Value) -> Option<&Value> {
    entry(status)["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["plugin"] == "host" && m["metric"] == "memory")
}

#[tokio::test]
async fn a_host_targets_samples_reach_status_with_units() {
    let server = TestServer::start(|_| prom(NODE)).await;
    let toml = format!(
        r#"
[[target]]
name = "{HOST}"
host = "127.0.0.1"

[target.settings.host.exporter]
url = "{}"
interval = "300ms"

[target.settings.host.memory]
interval = "300ms"
"#,
        server.url("/metrics")
    );
    let config: Config = toml::from_str(&toml).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");

    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let plugins = plugins(&store);
    let supervisor = build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    let report = supervisor.apply(targets.clone()).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let app = test_router_with(store, targets, plugins, None);

    let mut seen = Value::Null;
    for _ in 0..ATTEMPTS {
        seen = test_get(&app, "/api/status").await.json();
        if memory(&seen).is_some_and(|m| m["samples"]["available_bytes"].is_number()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    supervisor.shutdown().await;

    let m = memory(&seen).unwrap_or_else(|| panic!("{HOST} runs no memory metric: {seen}"));
    assert!(
        m["samples"]["available_bytes"].is_number(),
        "memory never reported available_bytes: {m}"
    );
    let declared = m["declared_samples"].as_array().unwrap();
    assert!(
        declared.contains(&json!({
            "name": "available_bytes",
            "unit": "bytes",
            "label": "Memory available",
        })),
        "memory's declared samples lack available_bytes in bytes: {m}"
    );
}

/// Whether `text` parses as a duration the way `beacon.toml` reads one:
/// as `[defaults] timeout`, through the config's own parser.
fn parses_as_a_duration(text: &str) -> bool {
    toml::from_str::<DefaultsSection>(&format!("timeout = {}", toml::Value::from(text))).is_ok()
}

#[tokio::test]
async fn plugin_defaults_reach_the_form_api() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let plugins = plugins(&store);
    let app = test_router_with(store, vec![], plugins, None);

    let manifests: Value = test_get(&app, "/api/plugins").await.json();
    let manifests = manifests.as_array().unwrap();
    let host = manifests
        .iter()
        .find(|p| p["plugin_id"] == "host")
        .unwrap_or_else(|| panic!("no host plugin in /api/plugins: {manifests:?}"));
    let cpu_interval = host["settings_schema"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["metric_id"] == "cpu" && f["key"] == "interval")
        .unwrap_or_else(|| panic!("host has no cpu interval field: {host}"));
    assert_eq!(cpu_interval["default"], "30s", "{cpu_interval}");

    let mut durations = 0;
    for manifest in manifests {
        for field in manifest["settings_schema"].as_array().unwrap() {
            if field["kind"] != "duration" {
                continue;
            }
            let Some(default) = field["default"].as_str() else {
                continue;
            };
            durations += 1;
            assert!(
                parses_as_a_duration(default),
                "{}: a default that does not parse as a duration: {field}",
                manifest["plugin_id"]
            );
        }
    }
    assert!(
        durations > 0,
        "no Duration field has a default: {manifests:?}"
    );
}

/// A `method` request to `path` through the real router over `state`.
async fn send(method: &str, path: &str, body: Option<&str>, state: &AppState) -> (u16, String) {
    let mut req = axum::http::Request::builder().method(method).uri(path);
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let res = router(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// `/api/status` through the real router over `state`.
async fn status(state: &AppState) -> Value {
    let (code, body) = send("GET", "/api/status", None, state).await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

/// The keys of the `[[target]]` named `db`, as written in the file.
fn keys_on_disk(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    let doc: toml::Table = toml::from_str(&text).unwrap();
    doc["target"]
        .as_array()
        .expect("[[target]] array")
        .iter()
        .filter_map(toml::Value::as_table)
        .find(|t| t.get("name").and_then(toml::Value::as_str) == Some(HOST))
        .unwrap_or_else(|| panic!("no target {HOST} in the file: {text}"))
        .keys()
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_null_removes_the_key_and_the_running_target_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("beacon.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"[store]
path = "{db}"

[defaults]
timeout = "4s"

[[target]]
name = "{HOST}"
host = "127.0.0.1"
port = 5432
timeout = "3s"
"#,
            db = dir.path().join("r.db").display(),
        ),
    )
    .unwrap();

    let (targets, errors) = Config::load(&config_path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");

    let store = store(&dir);
    let plugins = plugins(&store);
    let supervisor = Arc::new(build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    ));
    assert!(supervisor.apply(targets.clone()).await.failed.is_empty());
    let state = AppState {
        store,
        targets: Arc::new(RwLock::new(targets)),
        token: None,
        writer: Arc::new(ConfigWriter::new(config_path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: config_path.clone(),
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    // Before: the target's own timeout and port.
    let before = status(&state).await;
    assert_eq!(entry(&before)["timeout"], "3s", "{before}");
    assert_eq!(entry(&before)["address"], "127.0.0.1:5432", "{before}");

    let (code, body) = send(
        "PUT",
        &format!("/api/targets/{HOST}"),
        Some(&format!(
            r#"{{"name":"{HOST}","timeout":null,"port":null}}"#
        )),
        &state,
    )
    .await;
    let after = status(&state).await;
    supervisor.shutdown().await;
    assert_eq!(code, 200, "{body}");

    let keys = keys_on_disk(&config_path);
    assert!(
        !keys.iter().any(|k| k == "timeout" || k == "port"),
        "a null timeout or port is still in the file: {keys:?}"
    );
    assert!(
        keys.iter().any(|k| k == "host"),
        "the host was lost: {keys:?}"
    );

    // After the reload: the `[defaults]` timeout and no port.
    assert_eq!(entry(&after)["timeout"], "4s", "{after}");
    assert_eq!(entry(&after)["address"], "127.0.0.1", "{after}");
}
