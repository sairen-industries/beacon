//! `beacon backup` and `beacon restore` work on the database the config
//! names, and the daemon holds the lock that keeps a restore (or a second
//! daemon) off a database it is using (row 7.8).
//!
//! Rationale: the store's backup and restore are proven in core; this proves
//! the operator's front end reaches them with the daemon's own database
//! path, and that a running daemon really holds the lock, since a lock only
//! the tests take protects nothing.
//!
//! No network: the only target is the closed loopback port, and every
//! daemon listens on `127.0.0.1:0`. Each spawned daemon sits in a `Daemon`
//! guard that kills and waits on it on every exit path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::Utc;
use rusqlite::Connection;

/// How long a daemon gets to take its lock, or to refuse to start.
const DAEMON_BUDGET: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

/// A spawned daemon, killed and reaped however the test exits.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A temporary directory holding `beacon.toml`, whose store is
/// `data/beacon.db`, and one target on the closed loopback port.
struct Setup {
    dir: tempfile::TempDir,
    config: PathBuf,
    db: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("data").join("beacon.db");
        let config = dir.path().join("beacon.toml");
        std::fs::write(
            &config,
            format!(
                "[store]\npath = {db:?}\n\n[[target]]\nname = \"local\"\nurl = \"http://127.0.0.1:1/\"\n"
            ),
        )
        .unwrap();
        Self { dir, config, db }
    }

    fn data_dir(&self) -> PathBuf {
        self.db.parent().unwrap().to_path_buf()
    }

    /// `beacon --config <config> <args>`, with an empty environment.
    fn beacon(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_beacon"));
        cmd.env_clear().arg("--config").arg(&self.config);
        cmd
    }

    /// Start the daemon on `127.0.0.1:0`.
    fn daemon(&self, stderr: Stdio) -> Daemon {
        let child = self
            .beacon()
            .args(["--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        Daemon(child)
    }

    /// Wait for the daemon to create its database. The lock is taken
    /// before the store opens, so once the file exists the lock is held.
    fn wait_for_database(&self) {
        let deadline = Instant::now() + DAEMON_BUDGET;
        while !self.db.exists() {
            assert!(
                Instant::now() < deadline,
                "the daemon never created {}",
                self.db.display()
            );
            std::thread::sleep(POLL);
        }
    }

    /// File names in the data directory.
    fn data_files(&self) -> Vec<String> {
        std::fs::read_dir(self.data_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}

/// Record `n` probes into the store at `db`.
async fn seed(db: &Path, n: i64) {
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = SqliteStore::open(db).unwrap();
    for i in 0..n {
        store
            .record(&ProbeResult {
                key: TargetKey::new(TargetId("local".into()), "web-vitals", "uptime"),
                at: Utc::now() - chrono::Duration::seconds(n - i),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(40)),
                samples: vec![],
            })
            .await
            .unwrap();
    }
}

fn rows(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM probe_results", [], |r| r.get(0))
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn a_backup_and_a_restore_round_trip() {
    let s = Setup::new();
    seed(&s.db, 3).await;
    let bak = s.dir.path().join("b.db");

    let out = s.beacon().arg("backup").arg(&bak).output().unwrap();
    assert!(out.status.success(), "backup failed: {}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("backed up"),
        "stdout: {}",
        text(&out.stdout)
    );
    assert!(bak.exists(), "the backup file was not written");

    // Rows written after the backup must be gone once it is restored, so
    // the count below proves the restore swapped the backup in.
    seed(&s.db, 2).await;
    assert_eq!(rows(&s.db), 5);

    let out = s.beacon().arg("restore").arg(&bak).output().unwrap();
    assert!(
        out.status.success(),
        "restore failed: {}",
        text(&out.stderr)
    );
    let stdout = text(&out.stdout);
    assert!(stdout.contains("restored"), "stdout: {stdout}");
    assert!(stdout.contains("kept"), "stdout: {stdout}");
    assert_eq!(rows(&s.db), 3, "the live database is not the backup");
    assert!(
        s.data_files()
            .iter()
            .any(|f| f.starts_with("beacon.db.pre-restore-")),
        "the replaced database was not kept: {:?}",
        s.data_files()
    );
}

#[test]
fn restore_refuses_while_the_daemon_runs() {
    let s = Setup::new();
    let bak = s.dir.path().join("valid.db");
    drop(SqliteStore::open(&bak).unwrap());

    let daemon = s.daemon(Stdio::null());
    s.wait_for_database();

    let out = s.beacon().arg("restore").arg(&bak).output().unwrap();
    assert!(
        !out.status.success(),
        "a restore under a running daemon must fail"
    );
    assert!(
        text(&out.stderr).contains("stop it first"),
        "stderr: {}",
        text(&out.stderr)
    );
    let files = s.data_files();
    assert!(
        !files
            .iter()
            .any(|f| f.contains(".pre-restore-") || f == "beacon.db.restoring"),
        "a refused restore touched the data directory: {files:?}"
    );

    drop(daemon);
    let out = s.beacon().arg("restore").arg(&bak).output().unwrap();
    assert!(
        out.status.success(),
        "the restore must succeed once the daemon has stopped: {}",
        text(&out.stderr)
    );
}

#[test]
fn a_second_daemon_on_one_database_refuses_to_start() {
    let s = Setup::new();
    let _first = s.daemon(Stdio::null());
    s.wait_for_database();

    let mut second = s.daemon(Stdio::piped());
    let deadline = Instant::now() + DAEMON_BUDGET;
    let status = loop {
        if let Some(status) = second.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "a second daemon on the same database kept running"
        );
        std::thread::sleep(POLL);
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut second.0.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(
        !status.success(),
        "the second daemon exited 0; stderr: {stderr}"
    );
    assert!(
        stderr.contains("another BEACON is running"),
        "stderr: {stderr}"
    );
}
