#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `disk_io` check reads how busy the busiest disk was between two
//! scrapes (spec §5): Linux's `node_disk_io_time_seconds_total` per device
//! is busy seconds, Windows' `windows_logical_disk_idle_seconds_total` per
//! volume is idle seconds (without `_Total` and `HarddiskVolume*`), and
//! both are divided by the time between the scrapes. Only devices present
//! in both scrapes count. macOS's node_exporter reports no busy time, so
//! the check is Skipped there with that reason. A first sample, a failed
//! scrape and a counter reset are Skipped, never judged; thresholds are
//! the operator's.
//!
//! The pure functions take the elapsed seconds as an argument, so they run
//! on fixture text whose counters a helper bumps. Probes run against the
//! crate's loopback `TestServer`, serving one body per scrape in turn;
//! each tick primes the shared scrape the way the `exporter` check does,
//! then probes `disk_io`, which reuses it. Back-to-back ticks are
//! milliseconds apart, so through `probe` a counter that did not move reads
//! 0% busy and one bumped by a million seconds reads 100%; the tests that
//! need a figure in between supply the previous reading, taken a known time
//! ago, through `readings()`: no test sleeps.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::common::{platform, Platform};
use beacon_plugin_host::metrics::disk_io::{
    busiest, disk_times, DiskIoMetric, DiskIoRead, DiskTimes,
};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;
use chrono::{TimeDelta, Utc};

const DARWIN: &str = "node_exporter on macOS does not report disk busy time";
const NODE_MISSING: &str = "the scrape has no node_disk_io_time_seconds_total: \
     enable node_exporter's diskstats collector";
const WINDOWS_MISSING: &str = "the scrape has no windows_logical_disk_idle_seconds_total: \
     enable windows_exporter's logical_disk collector";
const NONE_LEFT: &str = "no disk to check: every disk in the scrape is excluded or unreadable";
const NO_PLATFORM: &str = "the scrape has neither node_exporter nor windows_exporter metrics";

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn families(text: &str) -> Families {
    Families::parse(text)
}

/// node_exporter's busy-time series for `device`, as the fixtures write it.
fn io(device: &str) -> String {
    format!("node_disk_io_time_seconds_total{{device=\"{device}\"}}")
}

/// windows_exporter's idle-time series for `volume`.
fn idle(volume: &str) -> String {
    format!("windows_logical_disk_idle_seconds_total{{volume=\"{volume}\"}}")
}

/// `text` with `secs` added to each named series. A series not in `text`
/// panics, so a typo cannot pass as "no change".
fn bump(text: &str, adds: &[(String, f64)]) -> String {
    let mut found = vec![false; adds.len()];
    let mut out = String::new();
    for line in text.lines() {
        let mut line = line.to_string();
        if !line.starts_with('#') {
            if let Some((series, value)) = line.clone().rsplit_once(' ') {
                for (i, (name, secs)) in adds.iter().enumerate() {
                    if series == name {
                        let v: f64 = value.parse().unwrap();
                        line = format!("{series} {}", v + secs);
                        found[i] = true;
                    }
                }
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    for (i, (name, _)) in adds.iter().enumerate() {
        assert!(found[i], "no series {name} to bump");
    }
    out
}

/// `text` with the sample line of `series` set to `value`; it must be there.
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

/// `text` with every sample of `family` multiplied by `factor`.
fn scale(text: &str, family: &str, factor: f64) -> String {
    let mut out = String::new();
    for line in text.lines() {
        match line.rsplit_once(' ') {
            Some((series, value)) if series.starts_with(family) && !line.starts_with('#') => {
                let v: f64 = value.parse().unwrap();
                out.push_str(&format!("{series} {}\n", v * factor));
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// `text` without the sample lines containing `needle`, which must be there.
fn without(text: &str, needle: &str) -> String {
    let before = text.lines().count();
    let out: String = text
        .lines()
        .filter(|l| l.starts_with('#') || !l.contains(needle))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(
        out.lines().count() < before,
        "no line with {needle} to drop"
    );
    out
}

/// Linux `sda` busy `secs` more seconds.
fn sda(text: &str, secs: f64) -> String {
    bump(text, &[(io("sda"), secs)])
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-6
}

fn times(text: &str) -> DiskTimes {
    let families = families(text);
    let platform = platform(&families).expect("an exporter's scrape");
    disk_times(&families, platform).unwrap()
}

fn map(entries: &[(&str, f64)]) -> BTreeMap<String, f64> {
    entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

#[test]
fn linux_busiest_device() {
    let base = fixture("node_linux.prom");
    assert_eq!(platform(&families(&base)), Some(Platform::NodeLinux));
    assert_eq!(
        disk_times(&families(&base), Platform::NodeLinux),
        Ok(DiskTimes::Busy(map(&[
            ("nvme0n1", 5678.912),
            ("sda", 1234.567)
        ])))
    );

    // Over 10 seconds, sda was busy 3 and nvme0n1 6: nvme0n1 at 60%.
    let next = bump(&base, &[(io("sda"), 3.0), (io("nvme0n1"), 6.0)]);
    let (device, pct) = busiest(&times(&base), &times(&next), 10.0).expect("judged");
    assert_eq!(device, "nvme0n1");
    assert!(close(pct, 60.0), "{pct}");

    // The other way round, sda leads.
    let next = bump(&base, &[(io("sda"), 8.0), (io("nvme0n1"), 1.0)]);
    let (device, pct) = busiest(&times(&base), &times(&next), 10.0).unwrap();
    assert_eq!(device, "sda");
    assert!(close(pct, 80.0), "{pct}");

    // A counter a little ahead of the wall clock is 100%, never more.
    let next = sda(&base, 15.0);
    let (device, pct) = busiest(&times(&base), &times(&next), 10.0).unwrap();
    assert_eq!(device, "sda");
    assert!(close(pct, 100.0), "clamped: {pct}");

    // Idle disks: 0%, the first by name.
    assert_eq!(
        busiest(&times(&base), &times(&base), 10.0),
        Some(("nvme0n1".to_string(), 0.0))
    );
}

#[test]
fn windows_busy_from_idle_excluding_total() {
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        let base = fixture(name);
        assert_eq!(platform(&families(&base)), Some(Platform::Windows));
        let DiskTimes::Idle(read) = times(&base) else {
            panic!("{name}: Windows reads idle time");
        };
        assert_eq!(
            read,
            map(&[("C:", 812345.67), ("D:", 823456.12)]),
            "{name}: _Total and HarddiskVolume1 are left out"
        );

        // Over 10 seconds C: sat idle 9 (10% busy) and D: 4 (60% busy).
        // _Total and HarddiskVolume1 did not move: 100% busy, were they read.
        let next = bump(&base, &[(idle("C:"), 9.0), (idle("D:"), 4.0)]);
        let (volume, pct) = busiest(&times(&base), &times(&next), 10.0).expect(name);
        assert_eq!(volume, "D:", "{name}");
        assert!(close(pct, 60.0), "{name}: {pct}");

        // Idle a little more than the wall clock is 0% busy, never less.
        let next = bump(&base, &[(idle("C:"), 12.0), (idle("D:"), 10.0)]);
        assert_eq!(
            busiest(&times(&base), &times(&next), 10.0),
            Some(("C:".to_string(), 0.0)),
            "{name}"
        );
    }
}

#[test]
fn darwin_is_skipped_with_its_reason() {
    let base = fixture("node_darwin.prom");
    assert_eq!(platform(&families(&base)), Some(Platform::NodeDarwin));
    assert_eq!(
        disk_times(&families(&base), Platform::NodeDarwin),
        Err(DiskIoRead::Skip(DARWIN.to_string()))
    );
}

#[test]
fn a_device_missing_from_one_scrape_is_left_out() {
    // Review Focus 3: sda is unplugged; nvme0n1 was busy 6 of 10 seconds.
    let base = fixture("node_linux.prom");
    let next = bump(&base, &[(io("sda"), 3.0), (io("nvme0n1"), 6.0)]);
    let unplugged = without(&next, "device=\"sda\"");
    let DiskTimes::Busy(read) = times(&unplugged) else {
        panic!("Linux reads busy time");
    };
    assert_eq!(read.keys().collect::<Vec<_>>(), vec!["nvme0n1"]);
    let (device, pct) =
        busiest(&times(&base), &times(&unplugged), 10.0).expect("a vanished device is not a reset");
    assert_eq!(device, "nvme0n1");
    assert!(close(pct, 60.0), "{pct}");

    // A device plugged in has no previous reading, so it is left out too,
    // however large its counter since boot.
    let plugged = format!("{next}{} 99999\n", io("sdb"));
    let (device, pct) = busiest(&times(&base), &times(&plugged), 10.0).unwrap();
    assert_eq!(device, "nvme0n1", "a new device is not a spike");
    assert!(close(pct, 60.0), "{pct}");

    // Windows: D: vanishes, E: appears with 0.5 s idle since boot.
    let base = fixture("windows_v031.prom");
    let next = bump(&base, &[(idle("C:"), 7.0), (idle("D:"), 1.0)]);
    let changed = format!("{}{} 0.5\n", without(&next, "volume=\"D:\""), idle("E:"));
    let (volume, pct) = busiest(&times(&base), &times(&changed), 10.0).unwrap();
    assert_eq!(volume, "C:");
    assert!(close(pct, 30.0), "{pct}");
}

#[test]
fn a_device_with_a_value_that_is_not_finite_is_left_out() {
    let base = fixture("node_linux.prom");
    let next = bump(&base, &[(io("sda"), 3.0), (io("nvme0n1"), 6.0)]);
    let broken = set(&next, &io("nvme0n1"), "NaN");
    let DiskTimes::Busy(read) = times(&broken) else {
        panic!("Linux reads busy time");
    };
    assert_eq!(read.keys().collect::<Vec<_>>(), vec!["sda"]);
    let (device, pct) = busiest(&times(&base), &times(&broken), 10.0).unwrap();
    assert_eq!(device, "sda");
    assert!(close(pct, 30.0), "{pct}");
}

#[test]
fn a_reset_is_skipped() {
    // Review Focus 2: an exporter restart or a reboot drops the counters.
    let base = fixture("node_linux.prom");
    let restarted = scale(&base, "node_disk_io_time_seconds_total", 0.001);
    assert_eq!(
        busiest(&times(&base), &times(&restarted), 10.0),
        None,
        "every counter went down"
    );

    // One device going back is a reset, even while another climbs.
    let one_back = bump(&base, &[(io("sda"), -100.0), (io("nvme0n1"), 5.0)]);
    assert_eq!(busiest(&times(&base), &times(&one_back), 10.0), None);

    // Windows: an idle counter going back.
    let win = fixture("windows_v031.prom");
    let back = bump(&win, &[(idle("C:"), -50.0), (idle("D:"), 5.0)]);
    assert_eq!(busiest(&times(&win), &times(&back), 10.0), None);

    // No time passed, or the clock went back: nothing to judge.
    let next = sda(&base, 3.0);
    assert_eq!(busiest(&times(&base), &times(&next), 0.0), None);
    assert_eq!(busiest(&times(&base), &times(&next), -5.0), None);
    assert!(busiest(&times(&base), &times(&next), 10.0).is_some());
}

#[test]
fn a_scrape_without_disk_times_is_unmeasured_naming_them() {
    let linux = without(
        &fixture("node_linux.prom"),
        "node_disk_io_time_seconds_total",
    );
    assert_eq!(
        disk_times(&families(&linux), Platform::NodeLinux),
        Err(DiskIoRead::Missing(NODE_MISSING.to_string()))
    );
    let windows = without(
        &fixture("windows_v031.prom"),
        "windows_logical_disk_idle_seconds_total",
    );
    assert_eq!(
        disk_times(&families(&windows), Platform::Windows),
        Err(DiskIoRead::Missing(WINDOWS_MISSING.to_string()))
    );

    // The family is there, but nothing in it can be judged.
    let win = fixture("windows_v031.prom");
    let only_system = without(&without(&win, "volume=\"C:\""), "volume=\"D:\"");
    assert_eq!(
        disk_times(&families(&only_system), Platform::Windows),
        Err(DiskIoRead::Missing(NONE_LEFT.to_string()))
    );
    let base = fixture("node_linux.prom");
    let all_nan = set(&set(&base, &io("sda"), "NaN"), &io("nvme0n1"), "NaN");
    assert_eq!(
        disk_times(&families(&all_nan), Platform::NodeLinux),
        Err(DiskIoRead::Missing(NONE_LEFT.to_string()))
    );
}

/// A host target `db` whose exporter is `url`, with `disk_io` as its
/// `[host.disk_io]` table when given.
fn host(url: &str, disk_io: Option<&str>) -> Target {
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
    if let Some(disk_io) = disk_io {
        tables.insert("disk_io".to_string(), toml::from_str(disk_io).unwrap());
    }
    t.settings.insert("host".into(), tables);
    t
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), the shared scraper, and `disk_io` reading it.
struct Rig {
    server: TestServer,
    scraper: Arc<Scraper>,
    disk_io: DiskIoMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, disk_io: Option<&str>) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let scraper = Arc::new(Scraper::new());
        let target = host(server.url("/metrics").as_str(), disk_io);
        Rig {
            disk_io: DiskIoMetric::new(scraper.clone()),
            server,
            scraper,
            target,
        }
    }

    /// One tick: the exporter scrapes afresh, then `disk_io` probes.
    async fn tick(&self) -> Measurement {
        let url = self.server.url("/metrics");
        let _ = self
            .scraper
            .scrape_fresh(&self.target.id, &url, self.target.timeout)
            .await;
        self.disk_io.probe(&self.target).await
    }

    /// Stand in for a reading of `text` taken `secs` seconds ago.
    fn seed(&self, text: &str, secs: i64) {
        self.disk_io.readings().swap(
            &self.target.id,
            self.server.url("/metrics").as_str(),
            Utc::now() - TimeDelta::seconds(secs),
            times(text),
        );
    }
}

fn skipped(reason: &str) -> Outcome {
    Outcome::Skipped {
        reason: reason.to_string(),
    }
}

fn busy_pct(m: &Measurement) -> f64 {
    assert_eq!(m.samples.len(), 1, "{:?}", m.samples);
    let (name, value) = &m.samples[0];
    assert_eq!(name, "busy_pct");
    *value
}

/// A million seconds of busy time: 100% over any gap between two ticks.
const FLAT_OUT: f64 = 1_000_000.0;

#[tokio::test]
async fn the_first_sample_waits() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base), prom(&base)], None).await;

    let first = rig.tick().await;
    assert_eq!(first.outcome, skipped("waiting for a second sample"));
    assert!(first.samples.is_empty());

    let second = rig.tick().await;
    assert_eq!(second.outcome, Outcome::Up { status: 0 });
    assert!(close(busy_pct(&second), 0.0), "{:?}", second.samples);
    assert_eq!(second.latency, None);

    assert_eq!(
        rig.server.requests(),
        2,
        "disk_io shares the exporter's scrape"
    );
}

#[tokio::test]
async fn the_same_scrape_twice_still_waits() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base), prom(&base)], None).await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let again = rig.disk_io.probe(&rig.target).await;
    assert_eq!(
        again.outcome,
        skipped("waiting for a second sample"),
        "the same scrape is no second sample"
    );
    assert_eq!(
        rig.server.requests(),
        1,
        "the second probe reused the scrape"
    );

    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
}

#[tokio::test]
async fn darwin_is_skipped_through_probe() {
    let base = fixture("node_darwin.prom");
    let rig = Rig::new(vec![prom(&base)], None).await;
    for _ in 0..2 {
        let m = rig.tick().await;
        assert_eq!(m.outcome, skipped(DARWIN));
        assert!(m.samples.is_empty());
    }
}

#[tokio::test]
async fn windows_reads_through_probe() {
    // A second of idle time on each volume: well over the milliseconds
    // between two ticks, so 0% busy. HarddiskVolume1 and _Total did not
    // move (100% busy, were they read).
    let base = fixture("windows_v031.prom");
    let next = bump(&base, &[(idle("C:"), 1.0), (idle("D:"), 1.0)]);
    let rig = Rig::new(vec![prom(&base), prom(&next)], None).await;
    rig.tick().await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert!(close(busy_pct(&m), 0.0), "{:?}", m.samples);
}

#[tokio::test]
async fn a_failed_scrape_is_skipped_and_restarts_the_pair() {
    let base = fixture("node_linux.prom");
    let s2 = sda(&base, FLAT_OUT);
    let rig = Rig::new(
        vec![prom(&base), prom(&base), status(503), prom(&s2), prom(&s2)],
        None,
    )
    .await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });

    let failed = rig.tick().await;
    assert_eq!(
        failed.outcome,
        skipped("no scrape: the exporter check reports why"),
        "the exporter check owns the outage"
    );
    assert!(failed.samples.is_empty());

    // Not judged against the scrape before the failure (100% busy): the
    // pair starts again.
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let again = rig.tick().await;
    assert_eq!(again.outcome, Outcome::Up { status: 0 });
    assert!(close(busy_pct(&again), 0.0), "{:?}", again.samples);
}

#[tokio::test]
async fn a_reset_through_probe_is_skipped_then_judged_afresh() {
    // Review Focus 2, through `probe`: never Down, never a wild percentage.
    let base = fixture("node_linux.prom");
    let restarted = scale(&base, "node_disk_io_time_seconds_total", 0.001);
    let rig = Rig::new(
        vec![prom(&base), prom(&base), prom(&restarted), prom(&restarted)],
        Some("down_above = 50"),
    )
    .await;

    rig.tick().await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
    let reset = rig.tick().await;
    assert_eq!(
        reset.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(reset.samples.is_empty());
    let judged = rig.tick().await;
    assert_eq!(judged.outcome, Outcome::Up { status: 0 });
    assert!(close(busy_pct(&judged), 0.0), "{:?}", judged.samples);
}

#[tokio::test]
async fn thresholds() {
    // The previous reading is supplied 100 seconds back, so sda's busy
    // seconds read as its percentage (less a hair for the tick itself).
    let base = fixture("node_linux.prom");
    let s30 = sda(&base, 30.0);
    let s60 = sda(&base, 60.0);
    let s90 = sda(&base, 90.0);
    let rig = Rig::new(
        vec![prom(&s30), prom(&s60), prom(&s90), prom(&s90), prom(&s90)],
        Some("degraded_above = 50\ndown_above = 80"),
    )
    .await;

    rig.seed(&base, 100);
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert!((busy_pct(&m) - 30.0).abs() < 0.1, "{:?}", m.samples);

    rig.seed(&base, 100);
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!((busy_pct(&m) - 60.0).abs() < 0.1, "{:?}", m.samples);

    rig.seed(&base, 100);
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::Check("sda 90.0% busy".into())
        }
    );
    assert!((busy_pct(&m) - 90.0).abs() < 0.1, "{:?}", m.samples);

    // Idle again: Up.
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });

    // The defaults: Degraded at 90%, never Down unless down_above is set.
    let s85 = sda(&base, 85.0);
    let flat_out = sda(&s85, FLAT_OUT);
    let rig = Rig::new(vec![prom(&s85), prom(&flat_out)], None).await;
    rig.seed(&base, 100);
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!(close(busy_pct(&m), 100.0), "{:?}", m.samples);

    // Windows: the reason names the volume.
    let win = fixture("windows_v031.prom");
    let rig = Rig::new(
        vec![prom(&bump(&win, &[(idle("C:"), 1.0), (idle("D:"), 1.0)]))],
        Some("down_above = 50"),
    )
    .await;
    rig.seed(&win, 1000);
    // C: and D: sat idle 1 s of 1000: 99.9% busy; C: leads by name.
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::Check("C: 99.9% busy".into())
        }
    );
}

#[tokio::test]
async fn a_scrape_without_disk_times_is_unmeasured_through_probe() {
    let no_io = without(
        &fixture("node_linux.prom"),
        "node_disk_io_time_seconds_total",
    );
    let rig = Rig::new(vec![prom(&no_io)], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: NODE_MISSING.into()
        }
    );

    // nginx's endpoint named as the exporter: neither platform.
    let rig = Rig::new(vec![prom(&fixture("nginx_stub.prom"))], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: NO_PLATFORM.into()
        }
    );
}

#[tokio::test]
async fn a_scrape_without_disk_times_restarts_the_pair() {
    // The family vanishes for one scrape: the reading before it is stale,
    // so the next is a first sample, not judged against it (s1 is 100%
    // busy against base).
    let base = fixture("node_linux.prom");
    let s1 = sda(&base, FLAT_OUT);
    let no_io = without(&base, "node_disk_io_time_seconds_total");
    let rig = Rig::new(vec![prom(&base), prom(&no_io), prom(&s1), prom(&s1)], None).await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    assert!(matches!(
        rig.tick().await.outcome,
        Outcome::Unmeasured { .. }
    ));
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample"),
        "the pair starts again after a scrape without disk times"
    );
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
}

#[tokio::test]
async fn forget_drops_the_reading() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base)], None).await;
    rig.tick().await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });

    rig.disk_io.forget(&rig.target.id);
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample"),
        "forgotten: a first sample again"
    );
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

#[tokio::test]
async fn the_describe_lines() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base), prom(&sda(&base, FLAT_OUT))], None).await;
    let busy = [("busy_pct".to_string(), 97.34)];

    // Before any probe breaches, a Degraded alert cannot name the device.
    assert_eq!(
        rig.disk_io
            .describe(&rig.target, &facts(AlertChange::Degraded, None, &busy)),
        Some("db: a disk is 97.3% busy".to_string())
    );
    assert_eq!(
        rig.disk_io
            .describe(&rig.target, &facts(AlertChange::Degraded, None, &[])),
        Some("db: a disk is busy".to_string()),
        "no sample to quote"
    );

    // A Down alert carries its reason, which names the device.
    let reason = DownReason::Check("nvme0n1 97.3% busy".into());
    assert_eq!(
        rig.disk_io
            .describe(&rig.target, &facts(AlertChange::Down, Some(&reason), &busy)),
        Some("db: nvme0n1 97.3% busy".to_string())
    );

    // A Degraded alert's facts carry no DownReason: the device is the
    // last breach's.
    rig.tick().await;
    {
        let o = rig.tick().await.outcome;
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "sda flat out: {o:?}"
        );
    }
    assert_eq!(
        rig.disk_io
            .describe(&rig.target, &facts(AlertChange::Degraded, None, &busy)),
        Some("db: sda 97.3% busy".to_string())
    );

    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            rig.disk_io.describe(&rig.target, &facts(change, None, &[])),
            Some("db: disk activity is back to normal".to_string())
        );
    }

    // Forgotten: the device is gone with the target.
    rig.disk_io.forget(&rig.target.id);
    assert_eq!(
        rig.disk_io
            .describe(&rig.target, &facts(AlertChange::Degraded, None, &busy)),
        Some("db: a disk is 97.3% busy".to_string())
    );
}

#[test]
fn prepare_rejects_out_of_range_thresholds_and_a_malformed_table() {
    let disk_io = DiskIoMetric::new(Arc::new(Scraper::new()));
    let url = "http://db.internal:9100/metrics";
    assert!(disk_io.prepare(&host(url, None)).is_ok());
    assert!(disk_io
        .prepare(&host(
            url,
            Some("interval = \"1m\"\ndegraded_above = 1\ndown_above = 100")
        ))
        .is_ok());

    for (table, names) in [
        ("degraded_above = 0", "degraded_above"),
        ("degraded_above = 101", "degraded_above"),
        ("down_above = 0", "down_above"),
        ("down_above = 101", "down_above"),
        ("down_above = 300", "down_above"),
        ("degraded_abve = 80", "degraded_abve"),
        ("interval = 30", "interval"),
    ] {
        let err = disk_io.prepare(&host(url, Some(table))).expect_err(table);
        assert!(
            err.0
                .starts_with("invalid [target.settings.host.disk_io]: "),
            "{table}: {}",
            err.0
        );
        assert!(err.0.contains(names), "{table}: {}", err.0);
    }
}

#[test]
fn disk_io_applies_once_the_exporter_is_named() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let disk_io = metrics
        .iter()
        .find(|m| m.id() == "disk_io")
        .expect("the plugin lists disk_io");
    assert_eq!(
        disk_io.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["busy_pct"]
    );
    assert_eq!(disk_io.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    assert!(disk_io.applies_to(&host("http://db.internal:9100/metrics", None)));
    let mut no_exporter = host("http://db.internal:9100/metrics", None);
    no_exporter.settings.clear();
    assert!(
        !disk_io.applies_to(&no_exporter),
        "no exporter: ping and port only"
    );
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host("http://db.internal:9100/metrics", None).settings;
    assert!(!disk_io.applies_to(&url_target), "only a host target");
}
