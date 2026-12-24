//! A daemon given an empty `BEACON_API_TOKEN` says so in its log.
//!
//! Rationale: an empty token counts as unset, so the daemon binds loopback
//! only. In a container that makes a published port reach nothing, and the
//! operator did set the variable (a compose `${BEACON_API_TOKEN}` with no
//! value). "No API token configured" would send them looking in the wrong
//! place, so the start-up warning names what happened: set, but empty.
//!
//! No network: the daemon listens on `127.0.0.1:0`, and its only target is
//! the closed loopback port. The daemon sits in a guard that kills and reaps
//! it on every exit path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A spawned daemon, killed and reaped however the test exits.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start the daemon on `127.0.0.1:0` with `token` as `BEACON_API_TOKEN` (or
/// without the variable), and return its log up to "API listening".
fn log_until_listening(token: Option<&str>) -> Vec<String> {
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

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_beacon"));
    cmd.env_clear().env("NO_COLOR", "1");
    if let Some(token) = token {
        cmd.env("BEACON_API_TOKEN", token);
    }
    let mut daemon = Daemon(
        cmd.arg("--config")
            .arg(&config)
            .args(["--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run the beacon binary"),
    );

    // The daemon's log goes to stdout. A thread reads it, so the wait below
    // can give up at its deadline instead of blocking on a silent pipe.
    let stdout = daemon.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut lines = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                let listening = line.contains("API listening");
                lines.push(line);
                if listening {
                    return lines;
                }
            }
            Err(_) => panic!("the daemon never said \"API listening\"; its log: {lines:#?}"),
        }
    }
}

#[test]
fn an_empty_token_is_named_in_the_startup_warning() {
    let lines = log_until_listening(Some(""));
    assert!(
        lines.iter().any(|l| l.contains("WARN")
            && l.contains("BEACON_API_TOKEN is set but empty")
            && l.contains("loopback only")),
        "the log must warn that BEACON_API_TOKEN was set but empty, and that the \
         daemon is on loopback only; its log: {lines:#?}"
    );
}

/// Control: with the variable absent the warning is the old one, and never
/// claims the token was set.
#[test]
fn an_unset_token_keeps_its_own_warning() {
    let lines = log_until_listening(None);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("WARN") && l.contains("no API token configured")),
        "its log: {lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("set but empty")),
        "its log: {lines:#?}"
    );
}
