//! `beacon replay` runs against a real database file and exits non-zero on
//! bad input, while plain `beacon` behaves as before.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;
use std::time::Duration;

use beacon_core::domain::{Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::store::migrate::CURRENT_VERSION;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{Duration as Chrono, TimeZone, Utc};

/// Five hours of a healthy https target: uptime every 30 s, perf every
/// 60 s, tls hourly, with the samples web-vitals' analysts read.
async fn fixture(path: &std::path::Path) {
    let store = SqliteStore::open(path).unwrap();
    let t0 = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
    let rec = |metric: &'static str, secs: i64, samples: Vec<(String, f64)>| ProbeResult {
        key: TargetKey::new(TargetId("shop".into()), "web-vitals", metric),
        at: t0 + Chrono::seconds(secs),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(120)),
        samples,
    };
    for s in (0..18_000).step_by(30) {
        store
            .record(&rec(
                "uptime",
                s,
                vec![("latency_ms".into(), 120.0 + (s % 7) as f64)],
            ))
            .await
            .unwrap();
        if s % 60 == 0 {
            store
                .record(&rec(
                    "perf",
                    s,
                    vec![("ttfb_ms".into(), 60.0 + (s % 5) as f64)],
                ))
                .await
                .unwrap();
        }
        if s % 3_600 == 0 {
            store
                .record(&rec("tls", s, vec![("days_remaining".into(), 60.0)]))
                .await
                .unwrap();
        }
    }
}

fn beacon() -> Command {
    Command::new(env!("CARGO_BIN_EXE_beacon"))
}

#[tokio::test]
async fn replay_prints_a_json_report_for_every_web_vitals_analyst() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("b.db");
    fixture(&db).await;
    let out = beacon()
        .args(["replay", "--db"])
        .arg(&db)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let analysts: Vec<&str> = v["targets"][0]["analysts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["analyst"].as_str().unwrap())
        .collect();
    assert_eq!(analysts, vec!["baseline"], "{analysts:?}");
}

#[tokio::test]
async fn replay_with_an_injected_fault_reports_detection() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("b.db");
    fixture(&db).await;
    let out = beacon()
        .args([
            "replay",
            "--analyst",
            "baseline",
            "--inject",
            "latency-step",
            "--json",
            "--db",
        ])
        .arg(&db)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v["targets"][0]["analysts"][0]["injection"]["faults"], 5,
        "{v}"
    );
}

#[tokio::test]
async fn replay_exits_non_zero_on_a_wrong_schema_or_unknown_target() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("b.db");
    fixture(&db).await;
    let out = beacon()
        .args(["replay", "--target", "nope", "--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(!out.status.success());
    rusqlite::Connection::open(&db)
        .unwrap()
        .pragma_update(None, "user_version", 3)
        .unwrap();
    let out = beacon().args(["replay", "--db"]).arg(&db).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("version 3") && err.contains(&format!("version {CURRENT_VERSION}")),
        "{err}"
    );
}

#[test]
fn the_daemon_arguments_are_unchanged() {
    let out = beacon().arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    for flag in [
        "--config",
        "--api-token",
        "--listen",
        "--health-check",
        "replay",
    ] {
        assert!(help.contains(flag), "{flag} missing from --help:\n{help}");
    }
}
