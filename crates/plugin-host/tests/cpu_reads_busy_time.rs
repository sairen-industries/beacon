#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `cpu` check reads busy time between two scrapes (spec §5): Linux
//! counts `iowait` as idle, macOS and Windows count `idle` only, and only
//! CPUs present in both scrapes count. A first sample, a failed scrape and
//! a counter reset are Skipped, never judged; thresholds are the operator's.
//!
//! The pure functions run on fixture text whose counters a helper bumps.
//! Probes run against the crate's loopback `TestServer`, serving one body
//! per scrape in turn; each tick primes the shared scrape the way the
//! `exporter` check does, then probes `cpu`, which reuses it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::common::{platform, Platform};
use beacon_plugin_host::metrics::cpu::{busy_pct, cpu_times, CpuMetric};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn families(text: &str) -> Families {
    Families::parse(text)
}

/// node_exporter's series for `cpu` in `mode`, as the fixtures write it.
fn node(cpu: &str, mode: &str) -> String {
    format!("node_cpu_seconds_total{{cpu=\"{cpu}\",mode=\"{mode}\"}}")
}

/// windows_exporter's series for `core` in `mode`.
fn win(core: &str, mode: &str) -> String {
    format!("windows_cpu_time_total{{core=\"{core}\",mode=\"{mode}\"}}")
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

/// `text` without the sample lines containing `needle`.
fn without(text: &str, needle: &str) -> String {
    text.lines()
        .filter(|l| l.starts_with('#') || !l.contains(needle))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// Linux CPU 0 busy `busy` more seconds and idle `idle` more.
fn step(text: &str, busy: f64, idle: f64) -> String {
    bump(
        text,
        &[(node("0", "user"), busy), (node("0", "idle"), idle)],
    )
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-6
}

#[test]
fn linux_busy_counts_iowait_as_idle() {
    let base = fixture("node_linux.prom");
    assert_eq!(platform(&families(&base)), Some(Platform::NodeLinux));
    // CPU 0: 6 user + 2 iowait + 2 idle; CPU 1: 2 system + 8 idle.
    // Busy is (6 + 2) of 20 = 40%; counting iowait as busy would say 50%.
    let next = bump(
        &base,
        &[
            (node("0", "user"), 6.0),
            (node("0", "iowait"), 2.0),
            (node("0", "idle"), 2.0),
            (node("1", "system"), 2.0),
            (node("1", "idle"), 8.0),
        ],
    );

    let prev = cpu_times(&families(&base), Platform::NodeLinux).unwrap();
    let cur = cpu_times(&families(&next), Platform::NodeLinux).unwrap();

    assert_eq!(prev.keys().collect::<Vec<_>>(), vec!["0", "1"]);
    let total0 = 81234.56 + 1203.18 + 0.0 + 12.43 + 310.77 + 45.02 + 3021.64 + 9876.31;
    let (busy, total) = prev["0"];
    assert!(close(total, total0), "all modes: {total} vs {total0}");
    assert!(
        close(busy, total0 - 81234.56 - 1203.18),
        "busy is all but idle and iowait: {busy}"
    );

    let pct = busy_pct(&prev, &cur).expect("time passed, nothing reset");
    assert!(close(pct, 40.0), "{pct}");
}

#[test]
fn darwin_and_windows_busy() {
    // macOS: no iowait. CPU 0: 3 user + 7 idle; CPU 1: 10 idle: 3 of 20.
    let base = fixture("node_darwin.prom");
    assert_eq!(platform(&families(&base)), Some(Platform::NodeDarwin));
    let next = bump(
        &base,
        &[
            (node("0", "user"), 3.0),
            (node("0", "idle"), 7.0),
            (node("1", "idle"), 10.0),
        ],
    );
    let prev = cpu_times(&families(&base), Platform::NodeDarwin).unwrap();
    let cur = cpu_times(&families(&next), Platform::NodeDarwin).unwrap();
    let total0 = 412345.67 + 0.0 + 23456.78 + 45678.9;
    assert!(close(prev["0"].1, total0), "{:?}", prev["0"]);
    assert!(close(prev["0"].0, total0 - 412345.67), "{:?}", prev["0"]);
    let pct = busy_pct(&prev, &cur).unwrap();
    assert!(close(pct, 15.0), "darwin {pct}");

    // windows_exporter, label `core`: core 0,0: 5 user + 5 privileged +
    // 10 idle; core 0,1: 20 idle: 10 of 40. Both exporter versions.
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        let base = fixture(name);
        assert_eq!(platform(&families(&base)), Some(Platform::Windows));
        let next = bump(
            &base,
            &[
                (win("0,0", "user"), 5.0),
                (win("0,0", "privileged"), 5.0),
                (win("0,0", "idle"), 10.0),
                (win("0,1", "idle"), 20.0),
            ],
        );
        let prev = cpu_times(&families(&base), Platform::Windows).unwrap();
        let cur = cpu_times(&families(&next), Platform::Windows).unwrap();
        assert_eq!(
            prev.keys().collect::<Vec<_>>(),
            vec!["0,0", "0,1"],
            "{name}"
        );
        let total = 123.45 + 654321.09 + 98.76 + 12345.67 + 23456.78;
        assert!(close(prev["0,0"].1, total), "{name} {:?}", prev["0,0"]);
        assert!(close(prev["0,0"].0, total - 654321.09), "{name}");
        let pct = busy_pct(&prev, &cur).unwrap();
        assert!(close(pct, 25.0), "{name} {pct}");
    }
}

#[test]
fn a_counter_reset_is_skipped() {
    // Review Focus 2: a reboot or restart drops the counters near zero.
    let base = fixture("node_linux.prom");
    let prev = cpu_times(&families(&base), Platform::NodeLinux).unwrap();
    let restarted = scale(&base, "node_cpu_seconds_total", 0.001);
    let cur = cpu_times(&families(&restarted), Platform::NodeLinux).unwrap();
    assert_eq!(busy_pct(&prev, &cur), None, "every counter went down");

    // One series going back is a reset too, even while the rest climb.
    let one_back = bump(
        &base,
        &[
            (node("0", "user"), 5.0),
            (node("0", "idle"), 5.0),
            (node("1", "idle"), -100.0),
        ],
    );
    let cur = cpu_times(&families(&one_back), Platform::NodeLinux).unwrap();
    assert_eq!(busy_pct(&prev, &cur), None, "CPU 1 went backwards");

    // The same reading twice: no time passed, nothing to judge.
    assert_eq!(busy_pct(&prev, &prev), None);
}

#[test]
fn a_cpu_missing_from_one_scrape_is_left_out() {
    // Review Focus 3: CPU 1 goes offline; CPU 0 is 5 busy of 10.
    let base = fixture("node_linux.prom");
    let prev = cpu_times(&families(&base), Platform::NodeLinux).unwrap();
    let next = step(&base, 5.0, 5.0);
    let offline = without(&next, "cpu=\"1\"");
    let cur = cpu_times(&families(&offline), Platform::NodeLinux).unwrap();
    assert_eq!(cur.keys().collect::<Vec<_>>(), vec!["0"]);
    let pct = busy_pct(&prev, &cur).unwrap();
    assert!(close(pct, 50.0), "a vanished CPU is not a drop: {pct}");

    // A CPU that comes online has no previous reading, so it is left out
    // too, however large its counters since boot.
    let online = format!(
        "{next}node_cpu_seconds_total{{cpu=\"2\",mode=\"idle\"}} 5\n\
         node_cpu_seconds_total{{cpu=\"2\",mode=\"user\"}} 99999\n"
    );
    let cur = cpu_times(&families(&online), Platform::NodeLinux).unwrap();
    assert_eq!(cur.keys().collect::<Vec<_>>(), vec!["0", "1", "2"]);
    let pct = busy_pct(&prev, &cur).unwrap();
    assert!(close(pct, 50.0), "a new CPU is not a spike: {pct}");
}

#[test]
fn a_cpu_with_a_value_that_is_not_finite_is_left_out() {
    // CPU 1's idle reads NaN: its time cannot be judged, so CPU 1 is left
    // out whole and CPU 0 (5 busy of 10) is judged alone.
    let base = fixture("node_linux.prom");
    let prev = cpu_times(&families(&base), Platform::NodeLinux).unwrap();
    let next = step(&base, 5.0, 5.0);
    let series = node("1", "idle");
    let broken: String = next
        .lines()
        .map(|l| match l.rsplit_once(' ') {
            Some((s, _)) if s == series => format!("{s} NaN\n"),
            _ => format!("{l}\n"),
        })
        .collect();
    assert!(broken.contains(&format!("{series} NaN")), "no {series}");
    let cur = cpu_times(&families(&broken), Platform::NodeLinux).unwrap();
    assert_eq!(cur.keys().collect::<Vec<_>>(), vec!["0"]);
    let pct = busy_pct(&prev, &cur).expect("CPU 0 is judged");
    assert!(close(pct, 50.0), "{pct}");
}

#[test]
fn a_scrape_without_cpu_times_is_unmeasured_naming_them() {
    let missing = "the scrape has no node_cpu_seconds_total or windows_cpu_time_total";
    let linux = without(&fixture("node_linux.prom"), "node_cpu_seconds_total");
    assert_eq!(
        cpu_times(&families(&linux), Platform::NodeLinux),
        Err(missing.to_string())
    );
    let windows = without(&fixture("windows_v031.prom"), "windows_cpu_time_total");
    assert_eq!(
        cpu_times(&families(&windows), Platform::Windows),
        Err(missing.to_string())
    );
}

/// A host target `db` whose exporter is `url`, with `cpu` as its
/// `[host.cpu]` table when given.
fn host(url: &str, cpu: Option<&str>) -> Target {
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
    if let Some(cpu) = cpu {
        tables.insert("cpu".to_string(), toml::from_str(cpu).unwrap());
    }
    t.settings.insert("host".into(), tables);
    t
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), the shared scraper, and `cpu` reading it.
struct Rig {
    server: TestServer,
    scraper: Arc<Scraper>,
    cpu: CpuMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, cpu: Option<&str>) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let scraper = Arc::new(Scraper::new());
        let target = host(server.url("/metrics").as_str(), cpu);
        Rig {
            cpu: CpuMetric::new(scraper.clone()),
            server,
            scraper,
            target,
        }
    }

    /// One tick: the exporter scrapes afresh, then `cpu` probes.
    async fn tick(&self) -> Measurement {
        let url = self.server.url("/metrics");
        let _ = self
            .scraper
            .scrape_fresh(&self.target.id, &url, self.target.timeout)
            .await;
        self.cpu.probe(&self.target).await
    }
}

fn skipped(reason: &str) -> Outcome {
    Outcome::Skipped {
        reason: reason.to_string(),
    }
}

fn cpu_pct(m: &Measurement) -> f64 {
    assert_eq!(m.samples.len(), 1, "{:?}", m.samples);
    let (name, value) = &m.samples[0];
    assert_eq!(name, "cpu_pct");
    *value
}

#[tokio::test]
async fn the_first_sample_waits() {
    let base = fixture("node_linux.prom");
    let next = step(&base, 3.0, 7.0);
    let rig = Rig::new(vec![prom(&base), prom(&next)], None).await;

    let first = rig.tick().await;
    assert_eq!(first.outcome, skipped("waiting for a second sample"));
    assert!(first.samples.is_empty());

    let second = rig.tick().await;
    assert_eq!(second.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&second), 30.0), "{:?}", second.samples);
    assert_eq!(second.latency, None);

    assert_eq!(rig.server.requests(), 2, "cpu shares the exporter's scrape");
}

#[tokio::test]
async fn the_same_scrape_twice_still_waits() {
    // Two cpu ticks inside one scrape's reuse window (tokio catching up
    // after a stall) read the same scrape: still one sample, not a reset.
    let base = fixture("node_linux.prom");
    let next = step(&base, 3.0, 7.0);
    let rig = Rig::new(vec![prom(&base), prom(&next)], None).await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let again = rig.cpu.probe(&rig.target).await;
    assert_eq!(
        again.outcome,
        skipped("waiting for a second sample"),
        "the same scrape is no second sample"
    );
    assert!(again.samples.is_empty());
    assert_eq!(
        rig.server.requests(),
        1,
        "the second probe reused the scrape"
    );

    // The pair is intact: the next scrape is judged against the first.
    let judged = rig.tick().await;
    assert_eq!(judged.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&judged), 30.0), "{:?}", judged.samples);
}

#[tokio::test]
async fn a_failed_scrape_is_skipped_and_restarts_the_pair() {
    let base = fixture("node_linux.prom");
    let s1 = step(&base, 1.0, 9.0);
    let s2 = step(&s1, 9.0, 1.0);
    let s3 = step(&s2, 2.0, 8.0);
    let rig = Rig::new(
        vec![prom(&base), prom(&s1), status(503), prom(&s2), prom(&s3)],
        None,
    )
    .await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let up = rig.tick().await;
    assert_eq!(up.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&up), 10.0), "{:?}", up.samples);

    let failed = rig.tick().await;
    assert_eq!(
        failed.outcome,
        skipped("no scrape: the exporter check reports why"),
        "the exporter check owns the outage"
    );
    assert!(failed.samples.is_empty());

    // Not judged against s1 (90% busy): the pair starts again.
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let again = rig.tick().await;
    assert_eq!(again.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&again), 20.0), "{:?}", again.samples);
}

#[tokio::test]
async fn a_counter_reset_through_probe_is_skipped_then_judged_afresh() {
    // Review Focus 2, through `probe`: never Down, never a wild percentage.
    let base = fixture("node_linux.prom");
    let s1 = step(&base, 2.0, 8.0);
    let restarted = scale(&s1, "node_cpu_seconds_total", 0.001);
    let after = step(&restarted, 3.0, 7.0);
    let rig = Rig::new(
        vec![prom(&base), prom(&s1), prom(&restarted), prom(&after)],
        None,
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
    assert!(close(cpu_pct(&judged), 30.0), "{:?}", judged.samples);
}

#[tokio::test]
async fn thresholds_make_it_degraded_then_down() {
    let base = fixture("node_linux.prom");
    let s40 = step(&base, 4.0, 6.0);
    let s60 = step(&s40, 6.0, 4.0);
    let s90 = step(&s60, 9.0, 1.0);
    let s10 = step(&s90, 1.0, 9.0);
    let rig = Rig::new(
        vec![prom(&base), prom(&s40), prom(&s60), prom(&s90), prom(&s10)],
        Some("degraded_above = 50\ndown_above = 80"),
    )
    .await;

    rig.tick().await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&m), 40.0));
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!(close(cpu_pct(&m), 60.0));
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::Check("CPU 90.0% busy".into())
        }
    );
    assert!(close(cpu_pct(&m), 90.0));
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });

    // The defaults: Degraded at 90%, never Down unless down_above is set.
    let s85 = step(&base, 8.5, 1.5);
    let s99 = step(&s85, 9.9, 0.1);
    let rig = Rig::new(vec![prom(&base), prom(&s85), prom(&s99)], None).await;
    rig.tick().await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!(close(cpu_pct(&m), 99.0));
}

#[tokio::test]
async fn a_scrape_without_cpu_times_is_unmeasured_through_probe() {
    let no_cpu = without(&fixture("node_linux.prom"), "node_cpu_seconds_total");
    let rig = Rig::new(vec![prom(&no_cpu)], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: "the scrape has no node_cpu_seconds_total or windows_cpu_time_total".into()
        }
    );

    // nginx's endpoint named as the exporter: neither platform.
    let rig = Rig::new(vec![prom(&fixture("nginx_stub.prom"))], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: "the scrape has neither node_exporter nor windows_exporter metrics".into()
        }
    );
}

#[tokio::test]
async fn a_scrape_without_cpu_times_restarts_the_pair() {
    // The CPU family vanishes for one scrape (the collector turned off and
    // on again): the reading before it is stale, so the next is a first
    // sample, not judged against it (s1 is 90% busy against base).
    let base = fixture("node_linux.prom");
    let s1 = step(&base, 9.0, 1.0);
    let no_cpu = without(&s1, "node_cpu_seconds_total");
    let s2 = step(&s1, 2.0, 8.0);
    let rig = Rig::new(vec![prom(&base), prom(&no_cpu), prom(&s1), prom(&s2)], None).await;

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
        "the pair starts again after a scrape without CPU times"
    );
    let judged = rig.tick().await;
    assert_eq!(judged.outcome, Outcome::Up { status: 0 });
    assert!(close(cpu_pct(&judged), 20.0), "{:?}", judged.samples);
}

#[tokio::test]
async fn forget_drops_the_reading() {
    let base = fixture("node_linux.prom");
    let s1 = step(&base, 1.0, 9.0);
    let s2 = step(&s1, 1.0, 9.0);
    let rig = Rig::new(vec![prom(&base), prom(&s1), prom(&s2)], None).await;
    rig.tick().await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });

    rig.cpu.forget(&rig.target.id);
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

#[test]
fn the_describe_lines() {
    let cpu = CpuMetric::new(Arc::new(Scraper::new()));
    let target = host("http://db.internal:9100/metrics", None);
    let busy = [("cpu_pct".to_string(), 97.34)];
    let reason = DownReason::Check("CPU 97.3% busy".into());

    assert_eq!(
        cpu.describe(&target, &facts(AlertChange::Down, Some(&reason), &busy)),
        Some("db: CPU 97.3% busy".to_string())
    );
    assert_eq!(
        cpu.describe(&target, &facts(AlertChange::Degraded, None, &busy)),
        Some("db: CPU 97.3% busy".to_string())
    );
    assert_eq!(
        cpu.describe(&target, &facts(AlertChange::Degraded, None, &[])),
        Some("db: CPU is busy".to_string()),
        "no sample to quote"
    );
    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            cpu.describe(&target, &facts(change, None, &[])),
            Some("db: CPU is back to normal".to_string())
        );
    }
}

#[test]
fn prepare_rejects_out_of_range_thresholds_and_a_malformed_table() {
    let cpu = CpuMetric::new(Arc::new(Scraper::new()));
    let url = "http://db.internal:9100/metrics";
    assert!(cpu.prepare(&host(url, None)).is_ok());
    assert!(cpu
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
        let err = cpu.prepare(&host(url, Some(table))).expect_err(table);
        assert!(
            err.0.starts_with("invalid [target.settings.host.cpu]: "),
            "{table}: {}",
            err.0
        );
        assert!(err.0.contains(names), "{table}: {}", err.0);
    }
}

#[test]
fn cpu_applies_once_the_exporter_is_named() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let cpu = metrics
        .iter()
        .find(|m| m.id() == "cpu")
        .expect("the plugin lists cpu");
    assert_eq!(
        cpu.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["cpu_pct"]
    );
    assert_eq!(cpu.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    assert!(cpu.applies_to(&host("http://db.internal:9100/metrics", None)));
    let mut no_exporter = host("http://db.internal:9100/metrics", None);
    no_exporter.settings.clear();
    assert!(
        !cpu.applies_to(&no_exporter),
        "no exporter: ping and port only"
    );
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host("http://db.internal:9100/metrics", None).settings;
    assert!(!cpu.applies_to(&url_target), "only a host target");
}
