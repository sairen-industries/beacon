//! A host target's exporter is scraped through the production wiring, and
//! every host metric's verdict reaches `/api/status` and its history.
//!
//! Rationale: every piece (the config's `[host.*]` tables, the opt-in, the
//! shared scrape, each metric's verdict, the plugin's registration) is
//! tested on its own. These traces prove they meet: a host target that
//! names its exporter runs all six exporter metrics beside network's and
//! reports them up; a stopped exporter pages once, from `exporter`, while
//! the metrics reading its scrape are Skipped, never Unmeasured (which
//! would open a BEACON fault alert for the customer's outage); a host
//! target that names no exporter runs no host metric; and `traffic` reads
//! its own URL with the operator's status label.
//!
//! The exporter is a loopback `TestServer` serving a real-shaped
//! node_exporter reply, whose CPU and disk counters advance on every
//! request so the counter metrics have a rate to judge.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::domain::Target;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::supervisor::{ApplyReport, Supervisor};
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use beacon_plugin_host::test_server::{prom, TestServer};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// node_exporter 1.12.1 on Linux with the systemd collector.
const NODE: &str = include_str!("../../plugin-host/tests/fixtures/node_linux_systemd.prom");

/// The host target that names its exporter.
const HOST: &str = "db";

/// The host target that names none.
const PLAIN: &str = "edge";

/// Poll attempts at 50 ms apart: ten seconds, far above a 300 ms tick.
const ATTEMPTS: usize = 200;

/// The exporter metrics a host target with an exporter runs, besides `traffic`.
const EXPORTER_METRICS: [&str; 6] = [
    "exporter",
    "cpu",
    "memory",
    "disk_space",
    "disk_io",
    "service",
];

/// The fixture with every `node_cpu_seconds_total` value advanced by
/// `n` seconds and every `node_disk_io_time_seconds_total` by `n` ms, so
/// two scrapes read a busy CPU well under 90% and an almost idle disk.
fn node_reply(n: u64) -> String {
    let n = n as f64;
    NODE.lines()
        .map(|line| {
            let step = if line.starts_with("node_cpu_seconds_total{") {
                n
            } else if line.starts_with("node_disk_io_time_seconds_total{") {
                n / 1000.0
            } else {
                return line.to_string();
            };
            let (series, value) = line.rsplit_once(' ').unwrap();
            let value: f64 = value.parse().unwrap();
            format!("{series} {}", value + step)
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// A node_exporter on loopback whose counters advance on every request.
async fn exporter() -> TestServer {
    let requests = AtomicU64::new(0);
    TestServer::start(move |_| prom(&node_reply(requests.fetch_add(1, Ordering::SeqCst) + 1))).await
}

/// A promhttp-shaped app counting requests under a `status` label, not
/// `code`: each request to it adds 100 requests, 10 of them 500s.
async fn app_metrics() -> TestServer {
    let requests = AtomicU64::new(0);
    TestServer::start(move |_| {
        let n = requests.fetch_add(1, Ordering::SeqCst) + 1;
        prom(&format!(
            "# HELP http_requests_total Total number of HTTP requests by status code and method.\n\
             # TYPE http_requests_total counter\n\
             http_requests_total{{method=\"get\",status=\"200\"}} {}\n\
             http_requests_total{{method=\"get\",status=\"500\"}} {}\n\
             # HELP go_goroutines Number of goroutines that currently exist.\n\
             # TYPE go_goroutines gauge\n\
             go_goroutines 23\n",
            n * 90,
            n * 10
        ))
    })
    .await
}

/// Two host targets from TOML through `Config::into_targets`: `db` names
/// the exporter at `exporter_url` (and `extra` host tables), `edge` names
/// nothing. Every host metric reads every 300 ms.
fn targets(exporter_url: &str, extra: &str) -> Vec<Target> {
    let mut toml = format!(
        r#"
[[target]]
name = "{HOST}"
host = "127.0.0.1"

[target.settings.host.exporter]
url = "{exporter_url}"
interval = "300ms"

[target.settings.host.cpu]
interval = "300ms"

[target.settings.host.memory]
interval = "300ms"

[target.settings.host.disk_space]
interval = "300ms"
# The fixture's /var is 88% full; the default 85 would read it Degraded.
degraded_above = 90

[target.settings.host.disk_io]
interval = "300ms"

[target.settings.host.service]
interval = "300ms"
names = "ssh"
"#
    );
    toml.push_str(extra);
    toml.push_str(&format!(
        r#"
[[target]]
name = "{PLAIN}"
host = "127.0.0.1"
"#
    ));
    let config: Config = toml::from_str(&toml).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 2);
    targets
}

/// The production wiring over one SQLite store: the configured plugins, a
/// running supervisor and a router over the same store and targets.
async fn wire(
    dir: &tempfile::TempDir,
    targets: Vec<Target>,
) -> (Supervisor, ApplyReport, axum::Router) {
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
    let app = test_router_with(store, targets, plugins, None);
    (supervisor, report, app)
}

/// Every target's `/api/status` entry.
async fn status(app: &axum::Router) -> Value {
    test_get(app, "/api/status").await.json()
}

fn entry<'a>(status: &'a Value, name: &str) -> &'a Value {
    status
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in /api/status: {status}"))
}

fn metric<'a>(target: &'a Value, plugin: &str, id: &str) -> Option<&'a Value> {
    target["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["plugin"] == plugin && m["metric"] == id)
}

fn host<'a>(target: &'a Value, id: &str) -> Option<&'a Value> {
    metric(target, "host", id)
}

/// Poll `/api/status` until `done` holds for it; the last status seen
/// either way.
async fn poll(app: &axum::Router, done: impl Fn(&Value) -> bool) -> (bool, Value) {
    let mut seen = Value::Null;
    for _ in 0..ATTEMPTS {
        seen = status(app).await;
        if done(&seen) {
            return (true, seen);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (false, seen)
}

/// `db`'s host metric `id` is up with sample `sample` set.
fn up_with(status: &Value, id: &str, sample: &str) -> bool {
    host(entry(status, HOST), id)
        .is_some_and(|m| m["state"] == "up" && m["samples"][sample].is_number())
}

/// Every exporter metric of `db` is up with its headline sample, and the
/// ssh service reads as running.
fn all_up(status: &Value) -> bool {
    host(entry(status, HOST), "exporter").is_some_and(|m| m["state"] == "up")
        && up_with(status, "cpu", "cpu_pct")
        && up_with(status, "memory", "used_pct")
        && up_with(status, "disk_space", "used_pct")
        && up_with(status, "disk_io", "busy_pct")
        && host(entry(status, HOST), "service")
            .is_some_and(|m| m["state"] == "up" && m["samples"]["running"] == 1.0)
}

#[tokio::test]
async fn an_exporter_target_reaches_status_with_every_host_metric() {
    let server = exporter().await;
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, report, app) = wire(&dir, targets(server.url("/metrics").as_str(), "")).await;
    assert!(report.failed.is_empty(), "{report:?}");

    let (up, seen) = poll(&app, all_up).await;
    assert!(up, "the host metrics never all read up: {seen}");
    let history: Value = test_get(
        &app,
        &format!("/api/targets/{HOST}/history?plugin=host&metric=cpu"),
    )
    .await
    .json();
    supervisor.shutdown().await;

    let target = entry(&seen, HOST);
    assert!(
        metric(target, "network", "ping").is_some(),
        "a host target keeps network's ping: {target}"
    );
    assert!(
        host(target, "traffic").is_none(),
        "no traffic url, no traffic check: {target}"
    );

    // Oldest first: a waiting Skipped precedes the first Up, since a
    // counter needs two scrapes before it has a rate.
    let rows: Vec<&Value> = history.as_array().unwrap().iter().rev().collect();
    let first_up = rows
        .iter()
        .position(|r| r["outcome"] == "up")
        .unwrap_or_else(|| panic!("cpu's history has no up: {history}"));
    assert!(
        rows[..first_up]
            .iter()
            .any(|r| r["outcome"] == "skipped" && r["reason"] == "waiting for a second sample"),
        "cpu was up before it had two samples: {history}"
    );
}

#[tokio::test]
async fn a_stopped_exporter_is_down_and_the_rest_skip() {
    let server = exporter().await;
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, report, app) = wire(&dir, targets(server.url("/metrics").as_str(), "")).await;
    assert!(report.failed.is_empty(), "{report:?}");

    let (up, seen) = poll(&app, all_up).await;
    assert!(up, "the host metrics never all read up: {seen}");

    server.stop().await;
    let readers = ["cpu", "memory", "disk_space", "disk_io"];
    let (settled, seen) = poll(&app, |status| {
        let target = entry(status, HOST);
        host(target, "exporter").is_some_and(|m| {
            m["state"] == "down"
                && m["last_reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("connect"))
        }) && readers.iter().all(|id| {
            host(target, id).is_some_and(|m| {
                m["last_outcome"] == "skipped"
                    && m["last_reason"]
                        .as_str()
                        .is_some_and(|r| r.contains("no scrape"))
            })
        })
    })
    .await;
    supervisor.shutdown().await;

    assert!(
        settled,
        "a stopped exporter must be down with a connect reason and the \
         readers skipped with \"no scrape\": {seen}"
    );
    let target = entry(&seen, HOST);
    for id in readers {
        let m = host(target, id).unwrap();
        assert_ne!(m["last_outcome"], "unmeasured", "{id}: {m}");
        assert_ne!(m["state"], "down", "one cause pages once: {id}: {m}");
    }
}

#[tokio::test]
async fn a_host_target_without_an_exporter_runs_no_host_metric() {
    let server = exporter().await;
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, report, app) = wire(&dir, targets(server.url("/metrics").as_str(), "")).await;

    // The wiring is running: `db`'s exporter has been scraped.
    let (running, seen) = poll(&app, |status| {
        host(entry(status, HOST), "exporter").is_some_and(|m| m["state"] == "up")
    })
    .await;
    assert!(running, "db's exporter never read up: {seen}");

    let plain = entry(&seen, PLAIN);
    let plugins: Vec<&Value> = plain["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["plugin"])
        .collect();
    assert!(
        !plugins.is_empty() && plugins.iter().all(|p| *p == "network"),
        "a host target with no exporter runs only network's checks: {plain}"
    );
    for id in EXPORTER_METRICS {
        assert!(
            host(entry(&seen, HOST), id).is_some(),
            "{HOST} runs {id}: {seen}"
        );
    }
    assert!(report.failed.is_empty(), "{report:?}");

    // And `edge` runs: its ping is probed.
    let (probed, seen) = poll(&app, |status| {
        metric(entry(status, PLAIN), "network", "ping")
            .is_some_and(|m| !m["last_probe_at"].is_null())
    })
    .await;
    supervisor.shutdown().await;
    assert!(probed, "{PLAIN}'s ping was never probed: {seen}");
}

#[tokio::test]
async fn traffic_reads_its_own_url_with_a_custom_status_label() {
    let server = exporter().await;
    let app_server = app_metrics().await;
    let traffic = format!(
        r#"
[target.settings.host.traffic]
url = "{}"
status_label = "status"
min_requests = 1
interval = "300ms"
"#,
        app_server.url("/metrics")
    );
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, report, app) =
        wire(&dir, targets(server.url("/metrics").as_str(), &traffic)).await;
    assert!(report.failed.is_empty(), "{report:?}");

    let (degraded, seen) = poll(&app, |status| {
        host(entry(status, HOST), "traffic").is_some_and(|m| {
            m["state"] == "degraded"
                && m["samples"]["error_pct"]
                    .as_f64()
                    .is_some_and(|v| (v - 10.0).abs() < 1e-9)
        })
    })
    .await;
    supervisor.shutdown().await;

    assert!(
        degraded,
        "10 in 100 requests failing with 5xx, counted under `status`, must \
         read Degraded at 10%: {seen}"
    );
    let m = host(entry(&seen, HOST), "traffic").unwrap();
    assert_eq!(m["last_outcome"], "degraded", "{m}");
    assert!(
        m["samples"]["requests_per_s"]
            .as_f64()
            .is_some_and(|r| r > 0.0),
        "{m}"
    );
    // A Degraded outcome carries its reason, as a Down one does.
    assert_eq!(
        m["last_reason"], "10.0% of requests failed with 5xx (10 of 100)",
        "{m}"
    );
}
