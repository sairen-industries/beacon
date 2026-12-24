//! Through the real binary: a key beacon.toml holds that BEACON does not
//! read is warned about at start and again on every reload, and never stops
//! a dashboard save.
//!
//! Rationale: `Config::load` only lists the keys; the daemon's `main` and
//! the API's `reload` are what log them, and a test of the loader alone
//! cannot show that either call is wired. The line is read back from the
//! daemon's own output.
//!
//! No network: the daemon listens on a free port on `127.0.0.1`, its
//! targets are the closed loopback port, and it sits in a guard that kills
//! and reaps it on every exit path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const API_TOKEN: &str = "api-secret-for-the-unknown-key-trace";

/// A spawned daemon, killed and reaped however the test exits.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_key_is_warned_about_at_start_and_on_reload() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("data").join("beacon.db");
    let config = dir.path().join("beacon.toml");
    std::fs::write(
        &config,
        format!(
            "[store]\npath = {store:?}\n\n[defaults]\nremind_evry = \"4h\"\n\n\
             [[target]]\nname = \"local\"\nurl = \"http://127.0.0.1:1/\"\n"
        ),
    )
    .unwrap();

    // A free loopback port: bind one, read it, and let it go.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();

    // The daemon's log goes to stdout.
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_beacon"))
            .env_clear()
            .env("BEACON_API_TOKEN", API_TOKEN)
            .env("NO_COLOR", "1")
            .arg("--config")
            .arg(&config)
            .arg("--listen")
            .arg(format!("127.0.0.1:{port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run the beacon binary"),
    );

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let up = client
            .get(format!("{base}/api/health"))
            .send()
            .await
            .is_ok_and(|res| res.status() == 200);
        if up {
            break;
        }
        assert!(Instant::now() < deadline, "the daemon never answered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let res = client
        .post(format!("{base}/api/targets"))
        .bearer_auth(API_TOKEN)
        .json(&serde_json::json!({"name": "second", "url": "http://127.0.0.1:1/"}))
        .send()
        .await
        .expect("the daemon answers");
    let status = res.status();
    let body = res.text().await.unwrap_or_default();
    assert_eq!(
        status, 200,
        "a dashboard save with an unknown key in the file: {body}"
    );
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(
        written.contains("remind_evry"),
        "the save dropped the operator's key:\n{written}"
    );

    // Kill the daemon so its stdout reaches end of file, then read it all.
    let _ = daemon.0.kill();
    let _ = daemon.0.wait();
    let mut log = String::new();
    daemon
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();

    let warned: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("beacon.toml: [defaults] has an unknown key \"remind_evry\""))
        .collect();
    assert_eq!(
        warned.len(),
        2,
        "the warning must appear once at start and once for the reload; its log:\n{log}"
    );
    assert!(
        warned.iter().all(|l| l.contains("WARN")),
        "the warning must be a WARN line: {warned:#?}"
    );
}
