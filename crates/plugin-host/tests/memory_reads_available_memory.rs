#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `memory` check reads available and total memory from one scrape
//! (spec §5): Linux's `MemAvailable` over `MemTotal`; macOS's free,
//! inactive and purgeable pages over its total; Windows' available bytes
//! over the physical total, or `windows_cs_physical_memory_bytes` before
//! windows_exporter v0.29. A zero total or a missing family cannot be
//! judged, so it is Unmeasured naming the families tried, never 100% used.
//!
//! The pure function runs on the fixtures, whose values are worked by hand
//! in the comments. Probes run against the crate's loopback `TestServer`;
//! each tick primes the shared scrape the way the `exporter` check does,
//! then probes `memory`, which reuses it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::common::{platform, Platform};
use beacon_plugin_host::metrics::memory::{available_and_total, MemoryMetric};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

const LINUX_MISSING: &str = "no usable memory in the scrape: tried \
     node_memory_MemAvailable_bytes / node_memory_MemTotal_bytes";
const DARWIN_MISSING: &str = "no usable memory in the scrape: tried \
     node_memory_free_bytes + node_memory_inactive_bytes + node_memory_purgeable_bytes \
     / node_memory_total_bytes";
const WINDOWS_MISSING: &str = "no usable memory in the scrape: tried \
     windows_memory_available_bytes / windows_memory_physical_total_bytes \
     or windows_cs_physical_memory_bytes";

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn families(text: &str) -> Families {
    Families::parse(text)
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

fn read(text: &str) -> Result<(f64, f64), String> {
    let families = families(text);
    let platform = platform(&families).expect("an exporter fixture");
    available_and_total(&families, platform)
}

#[test]
fn linux_darwin_windows_v031_and_v028_each_read() {
    let cases = [
        // node_memory_MemAvailable_bytes 2.147483648e+09 (2 GiB) of
        // node_memory_MemTotal_bytes 8.589934592e+09 (8 GiB). MemFree
        // (0.5 GiB) and Cached are not read.
        ("node_linux.prom", Platform::NodeLinux, 2.0, 8.0),
        ("node_linux_systemd.prom", Platform::NodeLinux, 2.0, 8.0),
        // free 1.073741824e+09 (1 GiB) + inactive 4.294967296e+09 (4 GiB)
        // + purgeable 5.36870912e+08 (0.5 GiB) = 5.5 GiB of
        // node_memory_total_bytes 1.7179869184e+10 (16 GiB). Active,
        // wired and compressed pages are in use; swap is not memory.
        ("node_darwin.prom", Platform::NodeDarwin, 5.5, 16.0),
        // windows_memory_available_bytes 6.442450944e+09 (6 GiB) of
        // windows_memory_physical_total_bytes 1.7179869184e+10 (16 GiB).
        ("windows_v031.prom", Platform::Windows, 6.0, 16.0),
        // windows_memory_available_bytes 2.147483648e+09 (2 GiB) of
        // windows_cs_physical_memory_bytes 8.589934592e+09 (8 GiB): v0.28
        // has no windows_memory_physical_total_bytes.
        ("windows_v028.prom", Platform::Windows, 2.0, 8.0),
    ];
    for (name, expected_platform, avail_gib, total_gib) in cases {
        let text = fixture(name);
        assert_eq!(
            platform(&families(&text)),
            Some(expected_platform),
            "{name}"
        );
        assert_eq!(
            read(&text),
            Ok((avail_gib * GIB, total_gib * GIB)),
            "{name}"
        );
    }
}

#[test]
fn windows_prefers_the_physical_total_over_the_old_name() {
    // Both totals present (a v0.29+ exporter with the cs collector on):
    // the current name wins.
    let text = format!(
        "{}windows_cs_physical_memory_bytes 4.294967296e+09\n",
        fixture("windows_v031.prom")
    );
    assert_eq!(read(&text), Ok((6.0 * GIB, 16.0 * GIB)));
}

#[test]
fn darwin_counts_a_missing_term_as_zero() {
    // No purgeable line: 1 GiB free + 4 GiB inactive of 16 GiB.
    let text = without(&fixture("node_darwin.prom"), "node_memory_purgeable_bytes");
    assert_eq!(read(&text), Ok((5.0 * GIB, 16.0 * GIB)));
    // Only free: 1 GiB of 16 GiB.
    let text = without(&text, "node_memory_inactive_bytes");
    assert_eq!(read(&text), Ok((GIB, 16.0 * GIB)));
}

#[test]
fn a_zero_total_is_unmeasured() {
    let linux = set(
        &fixture("node_linux.prom"),
        "node_memory_MemTotal_bytes",
        "0",
    );
    assert_eq!(read(&linux), Err(LINUX_MISSING.to_string()));

    let darwin = set(&fixture("node_darwin.prom"), "node_memory_total_bytes", "0");
    assert_eq!(read(&darwin), Err(DARWIN_MISSING.to_string()));

    let v031 = set(
        &fixture("windows_v031.prom"),
        "windows_memory_physical_total_bytes",
        "0",
    );
    assert_eq!(read(&v031), Err(WINDOWS_MISSING.to_string()));

    let v028 = set(
        &fixture("windows_v028.prom"),
        "windows_cs_physical_memory_bytes",
        "0",
    );
    assert_eq!(read(&v028), Err(WINDOWS_MISSING.to_string()));
}

#[test]
fn a_missing_family_is_unmeasured_naming_those_tried() {
    let linux = fixture("node_linux.prom");
    for family in [
        "node_memory_MemAvailable_bytes",
        "node_memory_MemTotal_bytes",
    ] {
        assert_eq!(
            read(&without(&linux, family)),
            Err(LINUX_MISSING.to_string()),
            "{family}"
        );
    }

    // macOS with none of the three available terms: not 100% used.
    let darwin = [
        "node_memory_free_bytes",
        "node_memory_inactive_bytes",
        "node_memory_purgeable_bytes",
    ]
    .iter()
    .fold(fixture("node_darwin.prom"), |text, f| without(&text, f));
    assert_eq!(read(&darwin), Err(DARWIN_MISSING.to_string()));

    let v031 = fixture("windows_v031.prom");
    assert_eq!(
        read(&without(&v031, "windows_memory_available_bytes")),
        Err(WINDOWS_MISSING.to_string())
    );
    assert_eq!(
        read(&without(&v031, "windows_memory_physical_total_bytes")),
        Err(WINDOWS_MISSING.to_string()),
        "v0.31 without either total"
    );
    let v028 = fixture("windows_v028.prom");
    assert_eq!(
        read(&without(&v028, "windows_cs_physical_memory_bytes")),
        Err(WINDOWS_MISSING.to_string()),
        "v0.28 without the cs collector"
    );
}

#[test]
fn a_value_that_is_not_finite_is_unmeasured() {
    // A NaN reading cannot be judged: never read as 100% or 0% used.
    let linux = fixture("node_linux.prom");
    for series in [
        "node_memory_MemAvailable_bytes",
        "node_memory_MemTotal_bytes",
    ] {
        assert_eq!(
            read(&set(&linux, series, "NaN")),
            Err(LINUX_MISSING.to_string()),
            "{series}"
        );
    }
    let darwin = set(
        &fixture("node_darwin.prom"),
        "node_memory_inactive_bytes",
        "NaN",
    );
    assert_eq!(read(&darwin), Err(DARWIN_MISSING.to_string()));
    let v031 = set(
        &fixture("windows_v031.prom"),
        "windows_memory_available_bytes",
        "+Inf",
    );
    assert_eq!(read(&v031), Err(WINDOWS_MISSING.to_string()));
}

#[test]
fn a_negative_available_value_is_unmeasured() {
    // Negative bytes cannot be judged: read as-is it is more than 100%
    // used, clamped to 100, a false Degraded or Down.
    let linux = set(
        &fixture("node_linux.prom"),
        "node_memory_MemAvailable_bytes",
        "-1",
    );
    assert_eq!(read(&linux), Err(LINUX_MISSING.to_string()));
    // One negative term among positive ones still spoils the sum.
    let darwin = set(
        &fixture("node_darwin.prom"),
        "node_memory_inactive_bytes",
        "-1",
    );
    assert_eq!(read(&darwin), Err(DARWIN_MISSING.to_string()));
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        let windows = set(&fixture(name), "windows_memory_available_bytes", "-1");
        assert_eq!(read(&windows), Err(WINDOWS_MISSING.to_string()), "{name}");
    }
}

/// A host target `db` whose exporter is `url`, with `memory` as its
/// `[host.memory]` table when given.
fn host(url: &str, memory: Option<&str>) -> Target {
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
    if let Some(memory) = memory {
        tables.insert("memory".to_string(), toml::from_str(memory).unwrap());
    }
    t.settings.insert("host".into(), tables);
    t
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), the shared scraper, and `memory` reading it.
struct Rig {
    server: TestServer,
    scraper: Arc<Scraper>,
    memory: MemoryMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, memory: Option<&str>) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let scraper = Arc::new(Scraper::new());
        let target = host(server.url("/metrics").as_str(), memory);
        Rig {
            memory: MemoryMetric::new(scraper.clone()),
            server,
            scraper,
            target,
        }
    }

    /// One tick: the exporter scrapes afresh, then `memory` probes.
    async fn tick(&self) -> Measurement {
        let url = self.server.url("/metrics");
        let _ = self
            .scraper
            .scrape_fresh(&self.target.id, &url, self.target.timeout)
            .await;
        self.memory.probe(&self.target).await
    }
}

fn samples(m: &Measurement) -> (f64, f64) {
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["used_pct", "available_bytes"],
        "{:?}",
        m.samples
    );
    (m.samples[0].1, m.samples[1].1)
}

fn down(reason: &str) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(reason.to_string()),
    }
}

#[tokio::test]
async fn each_platform_reads_through_probe() {
    for (name, used, avail_gib) in [
        ("node_linux.prom", 75.0, 2.0),
        ("node_darwin.prom", 65.625, 5.5),
        ("windows_v031.prom", 62.5, 6.0),
        ("windows_v028.prom", 75.0, 2.0),
    ] {
        let rig = Rig::new(vec![prom(&fixture(name))], None).await;
        let m = rig.tick().await;
        assert_eq!(m.outcome, Outcome::Up { status: 0 }, "{name}");
        assert_eq!(samples(&m), (used, avail_gib * GIB), "{name}");
        assert_eq!(m.latency, None, "{name}");
        assert_eq!(
            rig.server.requests(),
            1,
            "{name}: memory shares the exporter's scrape"
        );
    }
}

#[tokio::test]
async fn thresholds() {
    // node_linux: 2 GiB free of 8 GiB is 75% used.
    let base = fixture("node_linux.prom");

    let rig = Rig::new(vec![prom(&base)], Some("degraded_above = 75")).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "at the limit: {o:?}"
        );
    }
    assert_eq!(samples(&m), (75.0, 2.0 * GIB));

    let rig = Rig::new(vec![prom(&base)], Some("degraded_above = 76")).await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });

    let rig = Rig::new(
        vec![prom(&base)],
        Some("degraded_above = 50\ndown_above = 75"),
    )
    .await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("memory 75.0% used (2.0 GiB free)"));
    assert_eq!(samples(&m), (75.0, 2.0 * GIB), "Down keeps its samples");

    // 1288490188 bytes (just under 1.2 GiB) free of 8 GiB: 85.00000001%
    // used, at the limit; the reason rounds both to one decimal.
    let low = set(&base, "node_memory_MemAvailable_bytes", "1288490188");
    let rig = Rig::new(vec![prom(&low)], Some("down_above = 85")).await;
    assert_eq!(
        rig.tick().await.outcome,
        down("memory 85.0% used (1.2 GiB free)")
    );

    // 512 MiB free of 8 GiB: 93.75% used. The defaults: Degraded at 90,
    // never Down unless down_above is set.
    let lower = set(&base, "node_memory_MemAvailable_bytes", "536870912");
    let rig = Rig::new(vec![prom(&lower)], None).await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(samples(&m), (93.75, 512.0 * 1024.0 * 1024.0));
    let rig = Rig::new(vec![prom(&lower)], Some("down_above = 90")).await;
    assert_eq!(
        rig.tick().await.outcome,
        down("memory 93.8% used (512.0 MiB free)")
    );
}

#[tokio::test]
async fn more_available_than_total_reads_as_none_used() {
    // 9 GiB "available" of 8 GiB (an exporter's rounding): clamped to 0%
    // used, never a negative percentage.
    let over = set(
        &fixture("node_linux.prom"),
        "node_memory_MemAvailable_bytes",
        "9.663676416e+09",
    );
    let rig = Rig::new(vec![prom(&over)], None).await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(samples(&m), (0.0, 9.0 * GIB));
}

#[tokio::test]
async fn a_failed_scrape_is_skipped() {
    let base = fixture("node_linux.prom");
    let rig = Rig::new(vec![prom(&base), status(503), prom(&base)], None).await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
    let failed = rig.tick().await;
    assert_eq!(
        failed.outcome,
        Outcome::Skipped {
            reason: "no scrape: the exporter check reports why".into()
        },
        "the exporter check owns the outage"
    );
    assert!(failed.samples.is_empty());
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Up { status: 0 },
        "no pair to restart: the next scrape is judged at once"
    );
}

#[tokio::test]
async fn a_zero_total_is_unmeasured_through_probe() {
    let zero = set(
        &fixture("node_linux.prom"),
        "node_memory_MemTotal_bytes",
        "0",
    );
    let rig = Rig::new(vec![prom(&zero)], None).await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        Outcome::Unmeasured {
            reason: LINUX_MISSING.into()
        }
    );
    assert!(m.samples.is_empty());

    // nginx's endpoint named as the exporter: neither platform.
    let rig = Rig::new(vec![prom(&fixture("nginx_stub.prom"))], None).await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: "the scrape has neither node_exporter nor windows_exporter metrics".into()
        }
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
    let memory = MemoryMetric::new(Arc::new(Scraper::new()));
    let target = host("http://db.internal:9100/metrics", None);
    let used = [
        ("used_pct".to_string(), 93.75),
        ("available_bytes".to_string(), 512.0 * 1024.0 * 1024.0),
    ];
    let reason = DownReason::Check("memory 93.8% used (512.0 MiB free)".into());

    assert_eq!(
        memory.describe(&target, &facts(AlertChange::Down, Some(&reason), &used)),
        Some("db: memory 93.8% used".to_string())
    );
    assert_eq!(
        memory.describe(&target, &facts(AlertChange::Degraded, None, &used)),
        Some("db: memory 93.8% used".to_string())
    );
    assert_eq!(
        memory.describe(&target, &facts(AlertChange::Degraded, None, &[])),
        Some("db: memory is running low".to_string()),
        "no sample to quote"
    );
    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            memory.describe(&target, &facts(change, None, &[])),
            Some("db: memory is back to normal".to_string())
        );
    }
}

#[test]
fn prepare_rejects_out_of_range_thresholds_and_a_malformed_table() {
    let memory = MemoryMetric::new(Arc::new(Scraper::new()));
    let url = "http://db.internal:9100/metrics";
    assert!(memory.prepare(&host(url, None)).is_ok());
    assert!(memory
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
        let err = memory.prepare(&host(url, Some(table))).expect_err(table);
        assert!(
            err.0.starts_with("invalid [target.settings.host.memory]: "),
            "{table}: {}",
            err.0
        );
        assert!(err.0.contains(names), "{table}: {}", err.0);
    }
}

#[test]
fn memory_applies_once_the_exporter_is_named() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let memory = metrics
        .iter()
        .find(|m| m.id() == "memory")
        .expect("the plugin lists memory");
    assert_eq!(
        memory.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["used_pct", "available_bytes"]
    );
    assert_eq!(memory.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    assert!(memory.applies_to(&host("http://db.internal:9100/metrics", None)));
    let mut no_exporter = host("http://db.internal:9100/metrics", None);
    no_exporter.settings.clear();
    assert!(
        !memory.applies_to(&no_exporter),
        "no exporter: ping and port only"
    );
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host("http://db.internal:9100/metrics", None).settings;
    assert!(!memory.applies_to(&url_target), "only a host target");
}
