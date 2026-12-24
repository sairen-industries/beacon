//! Through the real binary: a target whose settings cannot be built at
//! start is reported as not running in `/api/status`, `/api/ready` and the
//! log, until a save fixes it; a hand edit that breaks a running target
//! leaves it running and says so.
//!
//! Rationale: `main.rs` publishes every parsed target before building any,
//! and only `main.rs` runs the start-up `apply`, so an in-process rig
//! cannot show that a target failing at start is reported from start. The
//! store is kept across two runs so the target has a stored state that a
//! restart could otherwise go on showing as current.
//!
//! No network: the daemon listens on a free port on `127.0.0.1`, both
//! targets are the closed loopback port 1, and each daemon sits in a guard
//! that kills and reaps it on every exit path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const API_TOKEN: &str = "api-secret-for-the-trace";

const CONFIG: &str = r#"
[[target]]
name = "steady"
host = "127.0.0.1"
port = 1

[[target]]
name = "nas"
host = "127.0.0.1"
port = 1
"#;

/// A spawned daemon, killed and reaped however the test exits, with its
/// stdout read on a thread so a full pipe never blocks it.
struct Daemon {
    child: Child,
    log: Option<std::thread::JoinHandle<String>>,
}

impl Daemon {
    fn start(config: &Path, port: u16) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_beacon"))
            .env_clear()
            .env("BEACON_API_TOKEN", API_TOKEN)
            .env("NO_COLOR", "1")
            .arg("--config")
            .arg(config)
            .arg("--listen")
            .arg(format!("127.0.0.1:{port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run the beacon binary");
        let mut stdout = child.stdout.take().unwrap();
        let log = std::thread::spawn(move || {
            let mut log = String::new();
            let _ = stdout.read_to_string(&mut log);
            log
        });
        Self {
            child,
            log: Some(log),
        }
    }

    /// Kill the daemon and return everything it logged.
    fn stop(mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.log.take().unwrap().join().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Api {
    client: reqwest::Client,
    base: String,
}

impl Api {
    fn new(port: u16) -> Self {
        Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            base: format!("http://127.0.0.1:{port}"),
        }
    }

    async fn wait_up(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let up = self
                .client
                .get(format!("{}/api/health", self.base))
                .send()
                .await
                .is_ok_and(|res| res.status() == 200);
            if up {
                return;
            }
            assert!(Instant::now() < deadline, "the daemon never answered");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn status(&self) -> Value {
        self.client
            .get(format!("{}/api/status", self.base))
            .bearer_auth(API_TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// `/api/ready`, with no token, as the container health check asks it.
    async fn ready(&self) -> (u16, Value) {
        let res = self
            .client
            .get(format!("{}/api/ready", self.base))
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.json().await.unwrap())
    }

    async fn put(&self, name: &str, body: &str) -> (u16, String) {
        let res = self
            .client
            .put(format!("{}/api/targets/{name}", self.base))
            .bearer_auth(API_TOKEN)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.text().await.unwrap())
    }

    /// Polls `/api/status` for up to 10 s until `done` holds of it.
    async fn until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let body = self.status().await;
            if done(&body) {
                return body;
            }
            assert!(Instant::now() < deadline, "{what}; last status: {body}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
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

fn probed(body: &Value, name: &str, metric: &str) -> bool {
    metrics_of(body, name)
        .iter()
        .any(|m| m["metric"] == metric && !m["last_probe_at"].is_null())
}

fn lines_with(log: &str, all: &[&str]) -> usize {
    log.lines()
        .filter(|line| all.iter().all(|s| line.contains(s)))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_cannot_start_is_reported_until_it_is_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("data").join("beacon.db");
    let config = dir.path().join("beacon.toml");
    std::fs::write(&config, format!("[store]\npath = {store:?}\n{CONFIG}")).unwrap();

    // 1. Run 1: nas is probed, so it has a stored state.
    let port = free_port();
    let daemon = Daemon::start(&config, port);
    let api = Api::new(port);
    api.wait_up().await;
    api.until("nas's port was never probed", |b| probed(b, "nas", "port"))
        .await;
    daemon.stop();

    // 2. A hand edit nas's ping refuses, then run 2.
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[target.settings.network.ping]\ncount = 500\n");
    std::fs::write(&config, &text).unwrap();
    let port = free_port();
    let daemon = Daemon::start(&config, port);
    let api = Api::new(port);
    api.wait_up().await;

    // 3. nas reads not running, whatever was stored; steady is probed.
    let body = api
        .until("steady was never probed", |b| probed(b, "steady", "port"))
        .await;
    let nas = metrics_of(&body, "nas");
    assert!(!nas.is_empty(), "{body}");
    for m in nas {
        assert_eq!(m["state"], "unknown", "{m}");
        assert_eq!(m["last_probe_at"], Value::Null, "{m}");
        let reason = m["last_reason"].as_str().unwrap_or_default();
        assert!(reason.starts_with("not running: "), "{m}");
        assert!(reason.contains("count must be 1 to 20, not 500"), "{m}");
    }

    // 4. Readiness fails, with a count and no name.
    let (code, ready) = api.ready().await;
    assert_eq!(code, 503, "{ready}");
    assert_eq!(ready["status"], "not_ready", "{ready}");
    assert_eq!(ready["targets_not_running"], 1, "{ready}");

    // 5. A reload from another target's save: nas fails to build again.
    let (code, body) = api
        .put("steady", r#"{"name":"steady","timeout":"9s"}"#)
        .await;
    assert_eq!(code, 200, "{body}");

    // 6. A save of nas that keeps the count is refused; one that fixes it
    // starts nas.
    let (code, body) = api.put("nas", r#"{"name":"nas","timeout":"9s"}"#).await;
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("count must be 1 to 20, not 500"), "{body}");
    let (code, body) = api
        .put(
            "nas",
            r#"{"name":"nas","settings":{"network":{"ping":{"count":5}}}}"#,
        )
        .await;
    assert_eq!(code, 200, "{body}");
    let (code, ready) = api.ready().await;
    assert_eq!(code, 200, "{ready}");
    assert_eq!(ready["targets_not_running"], 0, "{ready}");
    api.until("nas was never probed after its fix", |b| {
        probed(b, "nas", "port")
    })
    .await;

    // 7. A hand edit that breaks the running nas, picked up by a reload:
    // nas keeps running on its previous settings.
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("count = 5"), "{text}");
    std::fs::write(&config, text.replace("count = 5", "count = 500")).unwrap();
    let (code, body) = api
        .put("steady", r#"{"name":"steady","timeout":"8s"}"#)
        .await;
    assert_eq!(code, 200, "{body}");
    let (code, ready) = api.ready().await;
    assert_eq!(code, 200, "{ready}");
    let body = api.status().await;
    assert!(probed(&body, "nas", "port"), "{body}");

    // 8. One ERROR line per start or reload that left nas not running, and
    // one for the reload that left it on its previous settings.
    let log = daemon.stop();
    assert_eq!(
        lines_with(&log, &["ERROR", "nas", "configured but not running"]),
        2,
        "{log}"
    );
    assert_eq!(
        lines_with(
            &log,
            &["ERROR", "nas", "keeps running with its previous settings"]
        ),
        1,
        "{log}"
    );
}
