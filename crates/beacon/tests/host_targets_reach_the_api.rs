//! A host target runs the network plugin's checks through the production
//! wiring and reaches `/api/status`, and an edit that switches a URL target
//! to a host replaces its running web-vitals metrics with network's.
//!
//! A kind switch changes the target's (plugin, metric) pairs, so the
//! supervisor must stop the pairs that no longer apply and start the new
//! ones; the second trace checks both through the running task count.
//!
//! Rationale: every piece (config parsing, `applies_to`, the registered
//! plugin, the supervisor's change check, the API's edit) is tested on its
//! own. These traces prove they meet: a host target written in the config,
//! or switched to through the API, is actually probed by `port` and `ping`
//! and shown with its address and kind, never left running the website
//! checks it no longer applies to.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, test_get, test_router_with, AppState};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// The loopback ping needs unprivileged datagram ICMP; say how to allow it
/// when it is refused rather than let the failure read as a wiring bug.
const ICMP_HINT: &str = "if ping reads as unmeasured, this host refuses unprivileged \
datagram ICMP: allow it with `sysctl -w net.ipv4.ping_group_range=\"0 2147483647\"`";

/// Poll attempts at 20 ms apart: ten seconds, far above a loopback probe.
const ATTEMPTS: usize = 500;

fn entry<'a>(status: &'a Value, name: &str) -> &'a Value {
    status
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in /api/status: {status}"))
}

fn metric<'a>(target: &'a Value, plugin: &str, metric: &str) -> Option<&'a Value> {
    target["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["plugin"] == plugin && m["metric"] == metric)
}

/// A metric whose latest probe has landed and been judged.
fn probed(target: &Value, plugin: &str, name: &str) -> bool {
    metric(target, plugin, name)
        .is_some_and(|m| !m["last_probe_at"].is_null() && m["state"] != "unknown")
}

#[tokio::test]
async fn a_host_target_reaches_status_with_port_and_ping() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let config: Config = toml::from_str(&format!(
        r#"
[[target]]
name = "box"
host = "127.0.0.1"
port = {port}
timeout = "2s"

[target.settings.network.port]
interval = "1s"

[target.settings.network.ping]
interval = "1s"
count = 2
"#
    ))
    .unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);

    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("h.db")).unwrap());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), chrono::Utc::now())),
            proxmox: None,
        },
    )
    .unwrap();
    let supervisor = build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    let report = supervisor.apply(targets.clone()).await;
    assert!(report.failed.is_empty(), "{report:?}");

    let app = test_router_with(Arc::clone(&store), targets, plugins, None);
    let mut status = Value::Null;
    for _ in 0..ATTEMPTS {
        status = test_get(&app, "/api/status").await.json();
        let target = entry(&status, "box");
        if probed(target, "network", "port") && probed(target, "network", "ping") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    supervisor.shutdown().await;
    drop(listener);

    let target = entry(&status, "box");
    assert_eq!(target["address"], format!("127.0.0.1:{port}"), "{target}");
    assert_eq!(target["kind"], "host", "{target}");

    let port_status = metric(target, "network", "port")
        .unwrap_or_else(|| panic!("no network/port entry: {target}"));
    assert_eq!(port_status["state"], "up", "{port_status}");
    assert!(
        port_status["samples"]["connect_ms"].is_number(),
        "an open port reports its connect time: {port_status}"
    );

    let ping_status = metric(target, "network", "ping")
        .unwrap_or_else(|| panic!("no network/ping entry: {target}"));
    assert_eq!(ping_status["state"], "up", "{ICMP_HINT}: {ping_status}");
    assert_eq!(
        ping_status["samples"]["loss_pct"].as_f64(),
        Some(0.0),
        "{ICMP_HINT}: {ping_status}"
    );

    assert!(
        target["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["plugin"] != "web-vitals"),
        "a host target shows no website checks: {target}"
    );
}

async fn call(method: &str, path: &str, body: Option<&str>, state: AppState) -> (u16, String) {
    let mut req = axum::http::Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let res = router(state)
        .oneshot(
            req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn status_of(state: &AppState, name: &str) -> Value {
    let (code, body) = call("GET", "/api/status", None, state.clone()).await;
    assert_eq!(code, 200, "{body}");
    let status: Value = serde_json::from_str(&body).unwrap();
    entry(&status, name).clone()
}

#[tokio::test]
async fn switching_a_target_to_a_host_reaches_the_running_metrics() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("beacon.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "site"
url = "{url}"
"#,
            db = dir.path().join("s.db").display(),
            url = server.url("/"),
        ),
    )
    .unwrap();

    let (targets, errors) = Config::load(&config_path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), chrono::Utc::now())),
            proxmox: None,
        },
    )
    .unwrap();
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

    // The URL target is running its website checks before the switch.
    let mut before = Value::Null;
    for _ in 0..ATTEMPTS {
        before = status_of(&state, "site").await;
        if probed(&before, "web-vitals", "uptime") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        probed(&before, "web-vitals", "uptime"),
        "the URL target's uptime was never probed: {before}"
    );

    let (code, body) = call(
        "PUT",
        "/api/targets/site",
        Some(&format!(
            r#"{{"name":"site","host":"127.0.0.1","port":{port}}}"#
        )),
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{body}");

    let mut after = Value::Null;
    for _ in 0..ATTEMPTS {
        after = status_of(&state, "site").await;
        if probed(&after, "network", "port") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The PUT returns after its reload's `apply`, so what runs now is
    // settled: network's `port` and `ping`, and no website check left
    // probing a target that is no longer a website.
    let tasks = supervisor.task_counts().await;
    supervisor.shutdown().await;
    drop(listener);

    assert_eq!(
        (tasks.running, tasks.stopped),
        (2, 0),
        "only port and ping run for the switched target"
    );
    assert!(
        probed(&after, "network", "port"),
        "the switched target's port check never ran: {after}"
    );
    assert_eq!(
        metric(&after, "network", "port").unwrap()["state"],
        "up",
        "{after}"
    );
    assert!(
        metric(&after, "web-vitals", "uptime").is_none(),
        "a host target lists no website uptime: {after}"
    );
    assert_eq!(after["address"], format!("127.0.0.1:{port}"), "{after}");
    assert_eq!(after["kind"], "host", "{after}");

    let on_disk = Config::load(&config_path).unwrap();
    assert_eq!(on_disk.target.len(), 1);
    let section = &on_disk.target[0];
    assert_eq!(section.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(section.port, Some(port));
    assert_eq!(
        section.url, None,
        "the switched target keeps no url on disk"
    );
}
