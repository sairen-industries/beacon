//! Through the real binary: the back-off counts by the connection's peer
//! address, and the log names that address and never a token.
//!
//! Rationale: `main.rs` is the only place the listener is built, and the
//! only place a connection's peer address can be handed to the router. An
//! in-process router cannot show that it is: if that wiring is lost, every
//! client silently shares one count and the log says `addr=unknown`. And a
//! log line is where a guessed token, or the real one, would most easily
//! leak, so the lines are read back here from the daemon's own output.
//!
//! No network: the daemon listens on a free port on `127.0.0.1`, its only
//! target is the closed loopback port, and it sits in a guard that kills
//! and reaps it on every exit path. The test never waits for a refusal to
//! end.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const API_TOKEN: &str = "api-secret-for-the-trace";

/// A spawned daemon, killed and reaped however the test exits.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The status of `GET url`, and its `Retry-After` header if any.
async fn get(
    client: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
) -> (reqwest::StatusCode, Option<String>) {
    let mut req = client.get(url);
    if let Some(token) = bearer {
        req = req.bearer_auth(token);
    }
    let res = req.send().await.expect("the daemon answers");
    let retry_after = res
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (res.status(), retry_after)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_log_names_the_address_and_never_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("data").join("beacon.db");
    let config = dir.path().join("beacon.toml");
    std::fs::write(
        &config,
        format!(
            "[store]\npath = {store:?}\n\n[[target]]\nname = \"local\"\nurl = \"http://127.0.0.1:1/\"\n"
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
    let health = format!("{base}/api/health");
    let status = format!("{base}/api/status");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let up = client
            .get(&health)
            .send()
            .await
            .is_ok_and(|res| res.status() == 200);
        if up {
            break;
        }
        assert!(Instant::now() < deadline, "the daemon never answered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    for i in 0..10 {
        let (code, _) = get(&client, &status, Some(&format!("wrong-guess-{i}"))).await;
        assert_eq!(code, 401, "wrong token number {i}");
    }

    let (code, retry_after) = get(&client, &status, Some(API_TOKEN)).await;
    assert_eq!(code, 429, "the correct token, after ten wrong ones");
    let secs: u64 = retry_after
        .as_deref()
        .expect("a 429 carries Retry-After")
        .parse()
        .expect("Retry-After is whole seconds");
    assert!((1..=60).contains(&secs), "Retry-After: {secs}");

    let (code, _) = get(&client, &status, None).await;
    assert_eq!(code, 401, "no token, while the address is refused");
    let (code, _) = get(&client, &health, None).await;
    assert_eq!(code, 200, "/api/health, while the address is refused");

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
    let lines: Vec<&str> = log.lines().collect();

    // The message and the address are matched as two substrings of one
    // line: the formatter may put characters between a field's name and its
    // value. Probe lines carry `127.0.0.1` too (the target's URL), which is
    // why each check is made per line.
    let wrong: Vec<&&str> = lines
        .iter()
        .filter(|l| l.contains("wrong token presented"))
        .collect();
    assert_eq!(
        wrong.len(),
        10,
        "one line for each counted wrong token; the log:\n{log}"
    );
    assert!(
        wrong.iter().all(|l| l.contains("127.0.0.1")),
        "every \"wrong token presented\" line names the client's address; the log:\n{log}"
    );

    let refusing: Vec<&&str> = lines
        .iter()
        .filter(|l| l.contains("refusing tokens from this address"))
        .collect();
    assert_eq!(
        refusing.len(),
        1,
        "one line when the refusal starts; the log:\n{log}"
    );
    assert!(
        refusing[0].contains("127.0.0.1"),
        "the refusal line names the client's address; the log:\n{log}"
    );

    assert!(
        !lines.iter().any(|l| l.contains("wrong-guess-")),
        "a presented token reached the log:\n{log}"
    );
    assert!(
        !lines.iter().any(|l| l.contains(API_TOKEN)),
        "the configured token reached the log:\n{log}"
    );
}
