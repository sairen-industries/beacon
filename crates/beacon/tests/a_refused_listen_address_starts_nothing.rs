//! A refused listen address stops the daemon before anything starts.
//!
//! Rationale: an unauthenticated non-loopback `--listen` is refused, but the
//! refusal used to come after the store was opened and every probe task had
//! been spawned. The daemon probed and recorded, then exited; under a restart
//! policy it did so again on every restart. A misconfigured address must fail
//! before the data directory, the store or any probe exists.
//!
//! No network: the refusal happens before any probe, and the only target is
//! a closed loopback port in case one ever ran.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Child, Command, Stdio};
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
fn an_unauthenticated_wildcard_listen_exits_before_creating_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let store = data_dir.join("beacon.db");
    let config = dir.path().join("beacon.toml");
    std::fs::write(
        &config,
        format!(
            "[store]\npath = {store:?}\n\n[[target]]\nname = \"local\"\nurl = \"http://127.0.0.1:1/\"\n"
        ),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .env_clear()
        .arg("--config")
        .arg(&config)
        .arg("--listen")
        .arg("0.0.0.0:9")
        .output()
        .expect("run the beacon binary");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "must refuse to start; stderr: {stderr}"
    );
    assert!(
        stderr.contains("refusing to listen"),
        "must exit with the listen refusal; stderr: {stderr}"
    );
    assert!(
        !store.exists() && !data_dir.exists(),
        "a refused listen address must stop the daemon before it creates its data \
         directory or opens the store; stderr: {stderr}"
    );
}

/// `BEACON_API_TOKEN=` (a compose `${BEACON_API_TOKEN}` left unset) is an
/// empty token, not a token. It must not allow a network address: every
/// request with no `Authorization` header would present the same empty
/// credential.
#[test]
fn an_empty_api_token_does_not_allow_a_network_address() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let store = data_dir.join("beacon.db");
    let config = dir.path().join("beacon.toml");
    std::fs::write(
        &config,
        format!(
            "[store]\npath = {store:?}\n\n[[target]]\nname = \"local\"\nurl = \"http://127.0.0.1:1/\"\n"
        ),
    )
    .unwrap();

    // Not `.output()`: a daemon that accepts the empty token runs for ever.
    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_beacon"))
            .env_clear()
            .env("BEACON_API_TOKEN", "")
            .arg("--config")
            .arg(&config)
            .arg("--listen")
            .arg("0.0.0.0:0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run the beacon binary"),
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut exited = None;
    while exited.is_none() && !data_dir.exists() && Instant::now() < deadline {
        exited = daemon.0.try_wait().unwrap();
        if exited.is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let started = data_dir.exists();
    // Stop a daemon that started, so its stderr reaches end of file.
    let _ = daemon.0.kill();
    let status = match exited {
        Some(status) => status,
        None => daemon.0.wait().unwrap(),
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut daemon.0.stderr.take().unwrap(), &mut stderr).unwrap();

    assert!(
        !started && !store.exists(),
        "an empty BEACON_API_TOKEN must not let the daemon start on a network address, \
         but it created its data directory; stderr: {stderr}"
    );
    assert!(
        exited.is_some() && !status.success(),
        "must refuse to start; exited: {exited:?}; stderr: {stderr}"
    );
    assert!(
        stderr.contains("refusing to listen"),
        "must exit with the listen refusal; stderr: {stderr}"
    );
    // "set BEACON_API_TOKEN" alone sends the operator to a variable that is
    // already set. The refusal must say what is wrong with it.
    assert!(
        stderr.contains("BEACON_API_TOKEN is set but empty"),
        "the refusal must say the token is set but empty; stderr: {stderr}"
    );
}
