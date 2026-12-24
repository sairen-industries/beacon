#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `disk_space` check judges each disk in one scrape and forecasts
//! when it fills (spec §5): node_exporter's filesystems by mount point,
//! leaving out in-memory and virtual filesystems, read-only mounts and
//! sizes of 0; windows_exporter's logical disks by volume, leaving out
//! `_Total` and `HarddiskVolume*`. A mount whose numbers cannot be judged
//! (NaN, size 0, more available than its size) is left out, never read as
//! 0% or 100% full. The verdict is the worst mount's; its reason names the
//! mount, with every other mount that breaches after it.
//!
//! The pure function runs on the fixtures, whose values are worked by hand
//! in the comments. Probes run against the crate's loopback `TestServer`;
//! each tick primes the shared scrape the way the `exporter` check does,
//! then probes `disk_space`, which reuses it. The forecast needs an hour
//! of points, so those tests supply the history's older points through
//! `history()` and let the probe add the newest: no test sleeps.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::common::platform;
use beacon_plugin_host::metrics::disk_space::{mounts, DiskSpaceMetric, Mount};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;
use chrono::{TimeDelta, Utc};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

const NODE_MISSING: &str =
    "the scrape has no node_filesystem_size_bytes or node_filesystem_avail_bytes";
const WINDOWS_MISSING: &str = "the scrape has no windows_logical_disk_size_bytes or \
     windows_logical_disk_free_bytes: enable windows_exporter's logical_disk collector";
const NONE_LEFT: &str =
    "no disk to check: every filesystem in the scrape is excluded or unreadable";

// node_linux.prom's series.
const ROOT_SIZE: &str = r#"node_filesystem_size_bytes{device="/dev/sda1",device_error="",fstype="ext4",mountpoint="/"}"#;
const ROOT_AVAIL: &str = r#"node_filesystem_avail_bytes{device="/dev/sda1",device_error="",fstype="ext4",mountpoint="/"}"#;
const VAR_SIZE: &str = r#"node_filesystem_size_bytes{device="/dev/sda2",device_error="",fstype="ext4",mountpoint="/var"}"#;
const VAR_AVAIL: &str = r#"node_filesystem_avail_bytes{device="/dev/sda2",device_error="",fstype="ext4",mountpoint="/var"}"#;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// `text` with the sample line of `series` set to `value`. A series not
/// in `text` panics, so a typo cannot pass as "no change".
fn set(text: &str, series: &str, value: &str) -> String {
    let mut found = false;
    let out: String = text
        .lines()
        .map(|l| match l.rsplit_once(' ') {
            Some((s, _)) if s == series && !l.starts_with('#') => {
                found = true;
                format!("{s} {value}\n")
            }
            _ => format!("{l}\n"),
        })
        .collect();
    assert!(found, "no series {series} to set");
    out
}

/// `text` without the sample lines of `family`, which must be there.
fn without(text: &str, family: &str) -> String {
    let before = text.lines().count();
    let out: String = text
        .lines()
        .filter(|l| l.starts_with('#') || l.split([' ', '{']).next() != Some(family))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(out.lines().count() < before, "no family {family} to drop");
    out
}

fn read(text: &str, only: &[&str]) -> Result<Vec<Mount>, String> {
    let families = Families::parse(text);
    let platform = platform(&families).expect("an exporter fixture");
    let only: Vec<String> = only.iter().map(|s| s.to_string()).collect();
    mounts(&families, platform, &only)
}

fn mount(name: &str, size_gib: f64, avail_gib: f64) -> Mount {
    Mount {
        name: name.to_string(),
        size: size_gib * GIB,
        avail: avail_gib * GIB,
    }
}

fn names(read: &Result<Vec<Mount>, String>) -> Vec<String> {
    read.as_ref()
        .unwrap_or_else(|e| panic!("{e}"))
        .iter()
        .map(|m| m.name.clone())
        .collect()
}

#[test]
fn linux_mounts_after_exclusions() {
    // / is 20 GiB free of 50 GiB, /var 12 GiB of 100 GiB. /run (tmpfs)
    // and /boot/efi (read-only, nearly full) are left out.
    for name in ["node_linux.prom", "node_linux_systemd.prom"] {
        assert_eq!(
            read(&fixture(name), &[]),
            Ok(vec![mount("/", 50.0, 20.0), mount("/var", 100.0, 12.0)]),
            "{name}"
        );
    }

    // Every excluded fstype, each nearly full, beside the fixture's own.
    let mut text = fixture("node_linux.prom");
    for (fstype, at) in [
        ("tmpfs", "/dev/shm"),
        ("ramfs", "/mnt/ram"),
        ("overlay", "/var/lib/docker/overlay2/abc/merged"),
        ("squashfs", "/snap/core22/1122"),
        ("nsfs", "/run/netns/blue"),
        ("devtmpfs", "/dev"),
    ] {
        let labels =
            format!(r#"{{device="{fstype}",device_error="",fstype="{fstype}",mountpoint="{at}"}}"#);
        text.push_str(&format!(
            "node_filesystem_size_bytes{labels} 1.073741824e+09\n"
        ));
        text.push_str(&format!("node_filesystem_avail_bytes{labels} 1024\n"));
        text.push_str(&format!("node_filesystem_readonly{labels} 0\n"));
    }
    assert_eq!(names(&read(&text, &[])), vec!["/", "/var"]);

    // A mount with no readonly series is not read-only.
    let text = format!(
        "{}{}\n{}\n",
        fixture("node_linux.prom"),
        r#"node_filesystem_size_bytes{device="/dev/sdb1",device_error="",fstype="xfs",mountpoint="/data"} 2.147483648e+09"#,
        r#"node_filesystem_avail_bytes{device="/dev/sdb1",device_error="",fstype="xfs",mountpoint="/data"} 1.073741824e+09"#,
    );
    assert_eq!(names(&read(&text, &[])), vec!["/", "/var", "/data"]);
}

#[test]
fn darwin_and_windows_mounts() {
    // macOS: / is the sealed, read-only system volume; the data volume
    // is 200 GiB free of 460 GiB.
    assert_eq!(
        read(&fixture("node_darwin.prom"), &[]),
        Ok(vec![mount("/System/Volumes/Data", 460.0, 200.0)])
    );
    // Windows: C: 64 GiB free of 256, D: 900 of 1024. _Total and
    // HarddiskVolume1 are left out.
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        assert_eq!(
            read(&fixture(name), &[]),
            Ok(vec![mount("C:", 256.0, 64.0), mount("D:", 1024.0, 900.0)]),
            "{name}"
        );
    }
}

#[test]
fn nan_zero_size_and_overfull_mounts_are_ignored() {
    // Review Focus 4: each broken / leaves /var alone.
    let base = fixture("node_linux.prom");
    for (series, value) in [
        (ROOT_SIZE, "NaN"),
        (ROOT_AVAIL, "NaN"),
        (ROOT_SIZE, "0"),
        (ROOT_SIZE, "-1"),
        (ROOT_AVAIL, "-1"),
        (ROOT_SIZE, "+Inf"),
        // A quota filesystem: 60 GiB available of 50 GiB.
        (ROOT_AVAIL, "6.442450944e+10"),
    ] {
        assert_eq!(
            read(&set(&base, series, value), &[]),
            Ok(vec![mount("/var", 100.0, 12.0)]),
            "{series} {value}"
        );
    }
    // Windows: a NaN C: leaves D:.
    let windows = set(
        &fixture("windows_v031.prom"),
        r#"windows_logical_disk_free_bytes{volume="C:"}"#,
        "NaN",
    );
    assert_eq!(read(&windows, &[]), Ok(vec![mount("D:", 1024.0, 900.0)]));

    // Nothing left to judge: Unmeasured, never 0% or 100% full.
    let broken = set(&set(&base, ROOT_SIZE, "NaN"), VAR_SIZE, "0");
    assert_eq!(read(&broken, &[]), Err(NONE_LEFT.to_string()));
}

#[tokio::test]
async fn nan_zero_size_and_overfull_mounts_never_reach_a_reason() {
    // /var's size NaN and / overfull: nothing to judge.
    let text = set(
        &set(&fixture("node_linux.prom"), VAR_SIZE, "NaN"),
        ROOT_AVAIL,
        "6.442450944e+10",
    );
    let rig = Rig::new(vec![prom(&text)], None).await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Unmeasured {
            reason: NONE_LEFT.into()
        }
    );
    assert!(m.samples.is_empty());

    // /var's avail NaN with / judged: the reason names / alone, with no NaN.
    let text = set(&fixture("node_linux.prom"), VAR_AVAIL, "NaN");
    let rig = Rig::new(
        vec![prom(&text)],
        Some("degraded_above = 50\ndown_above = 60"),
    )
    .await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("/ is 60.0% full"));
    assert!(
        m.samples.iter().all(|(_, v)| v.is_finite()),
        "{:?}",
        m.samples
    );
}

#[test]
fn a_missing_family_is_unmeasured_naming_it() {
    let linux = fixture("node_linux.prom");
    for family in ["node_filesystem_size_bytes", "node_filesystem_avail_bytes"] {
        assert_eq!(
            read(&without(&linux, family), &[]),
            Err(NODE_MISSING.to_string()),
            "{family}"
        );
    }
    let windows = fixture("windows_v031.prom");
    for family in [
        "windows_logical_disk_size_bytes",
        "windows_logical_disk_free_bytes",
    ] {
        assert_eq!(
            read(&without(&windows, family), &[]),
            Err(WINDOWS_MISSING.to_string()),
            "{family}"
        );
    }
}

#[tokio::test]
async fn the_mounts_filter_and_a_missing_mount_is_down() {
    let linux = fixture("node_linux.prom");
    assert_eq!(names(&read(&linux, &["/var"])), vec!["/var"]);
    assert_eq!(names(&read(&linux, &["/", "/var"])), vec!["/", "/var"]);
    assert_eq!(
        read(&linux, &["/data"]),
        Ok(Vec::new()),
        "a named mount that is absent is the probe's to report"
    );
    // Windows volumes match whatever their letter's case.
    let windows = fixture("windows_v031.prom");
    assert_eq!(names(&read(&windows, &["c:"])), vec!["C:"]);

    // Spaces after commas and a trailing comma, as operators write them.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \" /var , \"")).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "/var is 88% full: {o:?}"
        );
    }
    let (used, free) = worst(&m);
    assert!((used - 88.0).abs() < 1e-9, "{used}");
    assert_eq!(free, 12.0 * GIB);

    // Only /: 60% full, Up.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \"/\"")).await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    let (used, free) = worst(&m);
    assert!((used - 60.0).abs() < 1e-9, "{used}");
    assert_eq!(free, 20.0 * GIB);

    // A named mount that is not there is Down, first, naming it; /var's
    // breach follows.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \"/var, /data,\"")).await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        down("/data is not in the scrape; /var is 88.0% full")
    );
    let (used, _) = worst(&m);
    assert!((used - 88.0).abs() < 1e-9, "the samples are /var's");

    // Nothing named is there: Down, with no samples to show.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \"/data\"")).await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("/data is not in the scrape"));
    assert!(m.samples.is_empty(), "{:?}", m.samples);

    // Only commas: no filter, every disk.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \" , ,\"")).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
}

#[tokio::test]
async fn a_named_mount_that_is_left_out_is_not_missing() {
    // /boot/efi is in the scrape but read-only, and /'s size is NaN: both
    // are left out as the exclusions say, never Down as "not in the
    // scrape", which would page for a disk that is there.
    let linux = set(&fixture("node_linux.prom"), ROOT_SIZE, "NaN");
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \"/var, /boot/efi, /\"")).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if r.starts_with("/var is ")),
            "/var alone, named in the reason: {o:?}"
        );
    }
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: /var is 88.0% full".to_string())
    );

    // Nothing named can be judged: Unmeasured, not Down and not Up.
    let rig = Rig::new(vec![prom(&linux)], Some("mounts = \"/boot/efi, /\"")).await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Unmeasured {
            reason: NONE_LEFT.into()
        }
    );
    assert!(m.samples.is_empty());

    // Windows' _Total named: left out too, with C: judged.
    let rig = Rig::new(
        vec![prom(&fixture("windows_v031.prom"))],
        Some("mounts = \"C:, _Total\"\ndegraded_above = 75"),
    )
    .await;
    {
        let o = rig.tick().await.outcome;
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
}

#[tokio::test]
async fn thresholds_pick_the_worst_mount() {
    // / is 60% full, /var 88%.
    let linux = fixture("node_linux.prom");

    // The defaults: Degraded at 85, Down at 95.
    let rig = Rig::new(vec![prom(&linux)], None).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let (used, free) = worst(&m);
    assert!((used - 88.0).abs() < 1e-9, "{used}");
    assert_eq!(free, 12.0 * GIB, "the fullest mount's free bytes");
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: /var is 88.0% full".to_string())
    );

    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 89")).await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    let (used, _) = worst(&m);
    assert!(
        (used - 88.0).abs() < 1e-9,
        "Up keeps the fullest mount's samples"
    );

    // Down on /var, with /'s Degraded breach after it.
    let rig = Rig::new(
        vec![prom(&linux)],
        Some("degraded_above = 50\ndown_above = 87"),
    )
    .await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("/var is 88.0% full; / is 60.0% full"));
    let (used, free) = worst(&m);
    assert!((used - 88.0).abs() < 1e-9, "Down keeps its samples");
    assert_eq!(free, 12.0 * GIB);

    // Both Degraded: the fuller first.
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 50")).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: /var is 88.0% full; / is 60.0% full".to_string())
    );

    // Both Down (/ exactly at the limit): the fuller first.
    let rig = Rig::new(
        vec![prom(&linux)],
        Some("degraded_above = 10\ndown_above = 60"),
    )
    .await;
    assert_eq!(
        rig.tick().await.outcome,
        down("/var is 88.0% full; / is 60.0% full")
    );

    // Windows: C: is 75% full, D: 12.1%.
    let rig = Rig::new(
        vec![prom(&fixture("windows_v031.prom"))],
        Some("degraded_above = 12\ndown_above = 75"),
    )
    .await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("C: is 75.0% full; D: is 12.1% full"));
    assert_eq!(worst(&m), (75.0, 64.0 * GIB));
}

/// An hour of `mount`'s free space before now, shrinking by `per_hour`
/// towards `now_avail`: 13 points 5 minutes apart, the oldest 64 minutes
/// ago, so the probe's own point makes the span over an hour.
fn seed(metric: &DiskSpaceMetric, target: &Target, mount: &str, now_avail: f64, per_hour: f64) {
    let now = Utc::now();
    let url = target.settings["host"]["exporter"]["url"].as_str().unwrap();
    for i in 0..13 {
        let ago = 64 - 5 * i;
        metric.history().add(
            &target.id,
            url,
            mount,
            now - TimeDelta::minutes(ago),
            now_avail + per_hour * ago as f64 / 60.0,
        );
    }
}

#[tokio::test]
async fn a_forecast_inside_fill_warning_is_degraded_with_its_mount() {
    // / has 20 GiB free and loses 12 GiB an hour: full in 1h40m. /var
    // (88%) stays under degraded_above = 90.
    let linux = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 90")).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let hours = hours_to_full(&m).expect("a forecast");
    assert!((hours - 20.0 / 12.0).abs() < 0.01, "{hours}");
    let (used, _) = worst(&m);
    assert!(
        (used - 88.0).abs() < 1e-9,
        "used_pct stays the fullest mount's"
    );
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: / will fill in 1h 40m".to_string())
    );

    // Outside a 1h fill_warning: Up, with the forecast still sampled.
    let rig = Rig::new(
        vec![prom(&linux)],
        Some("degraded_above = 90\nfill_warning = \"1h\""),
    )
    .await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert!(hours_to_full(&m).is_some_and(|h| (h - 20.0 / 12.0).abs() < 0.01));

    // /var Down by percentage comes first; /'s forecast follows it.
    let rig = Rig::new(vec![prom(&linux)], Some("down_above = 87")).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    assert_eq!(
        rig.tick().await.outcome,
        down("/var is 88.0% full; / will fill in 1h 40m")
    );

    // The soonest forecast is sampled: /var's 12 GiB at 24 GiB an hour
    // is 30 minutes.
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 90")).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    seed(&rig.disk, &rig.target, "/var", 12.0 * GIB, 24.0 * GIB);
    let m = rig.tick().await;
    let hours = hours_to_full(&m).expect("a forecast");
    assert!((hours - 0.5).abs() < 0.01, "{hours}");
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: /var will fill in 30m; / will fill in 1h 40m".to_string())
    );

    // Among equals the soonest to fill leads, not the fuller: / (60%)
    // fills in 1h40m, ahead of /var at 88% by percentage alone...
    let rig = Rig::new(vec![prom(&linux)], None).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: / will fill in 1h 40m; /var is 88.0% full".to_string())
    );

    // ...and ahead of /var's own later forecast: 12 GiB at 2 GiB an hour
    // is 6h.
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 90")).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    seed(&rig.disk, &rig.target, "/var", 12.0 * GIB, 2.0 * GIB);
    let m = rig.tick().await;
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &m.samples),
        Some("db: / will fill in 1h 40m; /var will fill in 6h".to_string())
    );

    // No history: no forecast, and no hours_to_full sample.
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 90")).await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(hours_to_full(&m), None);
}

#[tokio::test]
async fn a_zero_fill_warning_turns_the_forecast_off() {
    let linux = fixture("node_linux.prom");
    let rig = Rig::new(
        vec![prom(&linux)],
        Some("degraded_above = 90\nfill_warning = \"0s\""),
    )
    .await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 }, "never Degraded");
    assert_eq!(hours_to_full(&m), None, "no forecast at all");
    let (used, _) = worst(&m);
    assert!((used - 88.0).abs() < 1e-9, "{used}");
}

#[tokio::test]
async fn a_failed_scrape_is_skipped() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base), status(503), prom(&base)], None).await;
    {
        let o = rig.tick().await.outcome;
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let failed = rig.tick().await;
    assert_eq!(
        failed.outcome,
        Outcome::Skipped {
            reason: "no scrape: the exporter check reports why".into()
        },
        "the exporter check owns the outage"
    );
    assert!(failed.samples.is_empty());
    {
        let o = rig.tick().await.outcome;
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
}

#[tokio::test]
async fn a_scrape_from_neither_exporter_or_without_disks_is_unmeasured() {
    let rig = Rig::new(vec![prom(&fixture("nginx_stub.prom"))], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: "the scrape has neither node_exporter nor windows_exporter metrics".into()
        }
    );
    let text = without(&fixture("node_linux.prom"), "node_filesystem_avail_bytes");
    let rig = Rig::new(vec![prom(&text)], None).await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Unmeasured {
            reason: NODE_MISSING.into()
        }
    );
    assert!(m.samples.is_empty());
}

#[tokio::test]
async fn each_platform_reads_through_probe() {
    for (name, used, free_gib) in [
        ("node_linux.prom", 88.0, 12.0),
        // 200 GiB free of 460 GiB.
        ("node_darwin.prom", (1.0 - 200.0 / 460.0) * 100.0, 200.0),
        ("windows_v031.prom", 75.0, 64.0),
        ("windows_v028.prom", 75.0, 64.0),
    ] {
        let rig = Rig::new(vec![prom(&fixture(name))], Some("degraded_above = 100")).await;
        let m = rig.tick().await;
        assert_eq!(m.outcome, Outcome::Up { status: 0 }, "{name}");
        let (u, f) = worst(&m);
        assert!((u - used).abs() < 1e-9, "{name}: {u}");
        assert_eq!(f, free_gib * GIB, "{name}");
        assert_eq!(m.latency, None, "{name}");
        assert_eq!(
            rig.server.requests(),
            1,
            "{name}: disk_space shares the exporter's scrape"
        );
    }
}

/// A host target `db` whose exporter is `url`, with `disk` as its
/// `[host.disk_space]` table when given.
fn host(url: &str, disk: Option<&str>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("db".into());
    t.name = "db".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("db.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let mut tables = BTreeMap::new();
    tables.insert(
        "exporter".to_string(),
        toml::from_str(&format!("url = \"{url}\"")).unwrap(),
    );
    if let Some(disk) = disk {
        tables.insert("disk_space".to_string(), toml::from_str(disk).unwrap());
    }
    t.settings.insert("host".into(), tables);
    t
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), the shared scraper, and `disk_space` reading it.
struct Rig {
    server: TestServer,
    scraper: Arc<Scraper>,
    disk: DiskSpaceMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, disk: Option<&str>) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let scraper = Arc::new(Scraper::new());
        let target = host(server.url("/metrics").as_str(), disk);
        Rig {
            disk: DiskSpaceMetric::new(scraper.clone()),
            server,
            scraper,
            target,
        }
    }

    /// One tick: the exporter scrapes afresh, then `disk_space` probes.
    async fn tick(&self) -> Measurement {
        let url = self.server.url("/metrics");
        let _ = self
            .scraper
            .scrape_fresh(&self.target.id, &url, self.target.timeout)
            .await;
        self.disk.probe(&self.target).await
    }

    fn describe(
        &self,
        change: AlertChange,
        reason: Option<&DownReason>,
        samples: &[(String, f64)],
    ) -> Option<String> {
        self.disk
            .describe(&self.target, &facts(change, reason, samples))
    }
}

/// The fullest mount's (used_pct, free_bytes), the first two samples.
fn worst(m: &Measurement) -> (f64, f64) {
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names == ["used_pct", "free_bytes"] || names == ["used_pct", "free_bytes", "hours_to_full"],
        "{:?}",
        m.samples
    );
    (m.samples[0].1, m.samples[1].1)
}

fn hours_to_full(m: &Measurement) -> Option<f64> {
    m.samples
        .iter()
        .find(|(n, _)| n == "hours_to_full")
        .map(|(_, v)| *v)
}

fn down(reason: &str) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(reason.to_string()),
    }
}

fn facts<'a>(
    change: AlertChange,
    reason: Option<&'a DownReason>,
    samples: &'a [(String, f64)],
) -> AlertFacts<'a> {
    AlertFacts {
        change,
        reason,
        samples,
        outage: None,
    }
}

#[test]
fn the_describe_lines() {
    let disk = DiskSpaceMetric::new(Arc::new(Scraper::new()));
    let target = host("http://db.internal:9100/metrics", None);
    let samples = [
        ("used_pct".to_string(), 96.04),
        ("free_bytes".to_string(), 2.0 * GIB),
    ];
    let reason = DownReason::Check("/var is 96.0% full; / will fill in 3h 40m".into());
    assert_eq!(
        disk.describe(&target, &facts(AlertChange::Down, Some(&reason), &samples)),
        Some("db: /var is 96.0% full; / will fill in 3h 40m".to_string())
    );
    // A Degraded alert's facts carry no DownReason: before any probe has
    // named a mount, the samples speak.
    assert_eq!(
        disk.describe(&target, &facts(AlertChange::Degraded, None, &samples)),
        Some("db: a disk is 96.0% full".to_string())
    );
    assert_eq!(
        disk.describe(&target, &facts(AlertChange::Degraded, None, &[])),
        Some("db: a disk is running out of space".to_string()),
        "no sample to quote"
    );
    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            disk.describe(&target, &facts(change, None, &[])),
            Some("db: disk space is back to normal".to_string())
        );
    }
}

#[tokio::test]
async fn forget_drops_the_forecast_and_the_reason() {
    let linux = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&linux)], Some("degraded_above = 90")).await;
    seed(&rig.disk, &rig.target, "/", 20.0 * GIB, 12.0 * GIB);
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    rig.disk.forget(&rig.target.id);
    assert_eq!(
        rig.describe(AlertChange::Degraded, None, &[]),
        Some("db: a disk is running out of space".to_string()),
        "no stale mount after forget"
    );
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Up { status: 0 },
        "the history starts empty"
    );
    assert_eq!(hours_to_full(&m), None);
}

#[test]
fn prepare_rejects_out_of_range_thresholds_and_a_malformed_table() {
    let disk = DiskSpaceMetric::new(Arc::new(Scraper::new()));
    let url = "http://db.internal:9100/metrics";
    assert!(disk.prepare(&host(url, None)).is_ok());
    assert!(disk
        .prepare(&host(
            url,
            Some(
                "interval = \"1m\"\ndegraded_above = 1\ndown_above = 100\n\
                 fill_warning = \"0s\"\nmounts = \"/, /var\""
            )
        ))
        .is_ok());

    for (table, names) in [
        ("degraded_above = 0", "degraded_above"),
        ("degraded_above = 101", "degraded_above"),
        ("down_above = 0", "down_above"),
        ("down_above = 101", "down_above"),
        ("down_above = 300", "down_above"),
        ("fill_warning = 24", "fill_warning"),
        ("mounts = [\"/\"]", "mounts"),
        ("mount = \"/\"", "mount"),
    ] {
        let err = disk.prepare(&host(url, Some(table))).expect_err(table);
        assert!(
            err.0
                .starts_with("invalid [target.settings.host.disk_space]: "),
            "{table}: {}",
            err.0
        );
        assert!(err.0.contains(names), "{table}: {}", err.0);
    }
}

#[test]
fn disk_space_applies_once_the_exporter_is_named() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let disk = metrics
        .iter()
        .find(|m| m.id() == "disk_space")
        .expect("the plugin lists disk_space");
    assert_eq!(
        disk.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["used_pct", "free_bytes", "hours_to_full"]
    );
    assert_eq!(disk.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    assert!(disk.applies_to(&host("http://db.internal:9100/metrics", None)));
    let mut no_exporter = host("http://db.internal:9100/metrics", None);
    no_exporter.settings.clear();
    assert!(
        !disk.applies_to(&no_exporter),
        "no exporter: ping and port only"
    );
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host("http://db.internal:9100/metrics", None).settings;
    assert!(!disk.applies_to(&url_target), "only a host target");
}
