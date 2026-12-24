//! The daemon runs the watch that says when BEACON cannot write its
//! database.
//!
//! Rationale: `watch_writes` is tested on its own in beacon-core; this
//! proves `main` spawns it, by reading the line the watch logs on entry from
//! the real binary's output.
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

#[test]
fn the_daemon_watches_that_the_database_can_be_written() {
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

    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_beacon"))
            .env_clear()
            .env("NO_COLOR", "1")
            .arg("--config")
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
                let watching = line.contains("watching that the database can be written");
                lines.push(line);
                if watching {
                    return;
                }
            }
            Err(_) => panic!(
                "the daemon never said it is watching that the database can be written; \
                 its log: {lines:#?}"
            ),
        }
    }
}
