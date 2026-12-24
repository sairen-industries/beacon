#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `service` check reads the state of each service the operator names
//! from one scrape (spec §5): node_exporter's `node_systemd_unit_state`
//! (with `--collector.systemd`) on Linux, and windows_exporter's
//! `windows_service_state` on Windows. The current state is the series
//! whose value is 1. A running service is Up, one starting or stopping is
//! Degraded, and a stopped, failed or unlisted one is Down naming it. The
//! names are matched the way operators write them: `nginx` for
//! `nginx.service`, and Windows names without regard to case. A scrape
//! without the family is Unmeasured, saying how to enable it; a failed
//! scrape is Skipped, since the `exporter` check reports that outage.
//!
//! The pure functions run on the fixtures. Probes run against the crate's
//! loopback `TestServer`; each tick primes the shared scrape the way the
//! `exporter` check does, then probes `service`, which reuses it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::common::{platform, Platform};
use beacon_plugin_host::metrics::service::{parse_names, states, ServiceHealth, ServiceMetric};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;

use ServiceHealth::{Changing, Running, Stopped, Unlisted};

const LINUX_MISSING: &str =
    "node_exporter has no systemd collector: start it with --collector.systemd";
const DARWIN_MISSING: &str = "node_exporter on macOS has no service states";
const WINDOWS_MISSING: &str =
    "no windows_service_state in the scrape: enable windows_exporter's service collector";
const NO_PLATFORM: &str = "the scrape has neither node_exporter nor windows_exporter metrics";

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn families(text: &str) -> Families {
    Families::parse(text)
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|n| n.to_string()).collect()
}

/// `states` on `text`, whose platform is detected as the metric does.
fn read(text: &str, list: &[&str]) -> Result<Vec<(String, String, ServiceHealth)>, String> {
    let families = families(text);
    let platform = platform(&families).expect("an exporter's scrape");
    states(&families, platform, &names(list))
}

fn row(name: &str, state: &str, health: ServiceHealth) -> (String, String, ServiceHealth) {
    (name.to_string(), state.to_string(), health)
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

/// A systemd unit's five state series, with `current` at 1.
fn unit(name: &str, current: &str) -> String {
    ["activating", "active", "deactivating", "failed", "inactive"]
        .iter()
        .map(|s| {
            let v = u8::from(*s == current);
            format!(
                "node_systemd_unit_state{{name=\"{name}\",state=\"{s}\",type=\"simple\"}} {v}\n"
            )
        })
        .collect()
}

/// A Windows service's seven state series, with `current` at 1.
fn win_service(name: &str, current: &str) -> String {
    [
        "continue pending",
        "pause pending",
        "paused",
        "running",
        "start pending",
        "stop pending",
        "stopped",
    ]
    .iter()
    .map(|s| {
        let v = u8::from(*s == current);
        format!("windows_service_state{{name=\"{name}\",state=\"{s}\"}} {v}\n")
    })
    .collect()
}

#[test]
fn systemd_states_from_the_fixture() {
    let base = fixture("node_linux_systemd.prom");
    assert_eq!(platform(&families(&base)), Some(Platform::NodeLinux));
    assert_eq!(
        read(&base, &["ssh", "postgresql", "nginx"]),
        Ok(vec![
            row("ssh.service", "active", Running),
            row("postgresql.service", "failed", Stopped),
            row("nginx.service", "activating", Changing),
        ])
    );

    // The other two systemd states, on units added to the fixture.
    let more = format!(
        "{base}{}{}",
        unit("cron.service", "deactivating"),
        unit("redis.service", "inactive")
    );
    assert_eq!(
        read(&more, &["cron", "redis"]),
        Ok(vec![
            row("cron.service", "deactivating", Changing),
            row("redis.service", "inactive", Stopped),
        ])
    );
}

#[test]
fn windows_states_from_the_fixture() {
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        let base = fixture(name);
        assert_eq!(platform(&families(&base)), Some(Platform::Windows));
        assert_eq!(
            read(&base, &["postgresql", "Spooler"]),
            Ok(vec![
                row("postgresql", "running", Running),
                row("Spooler", "stopped", Stopped),
            ]),
            "{name}"
        );

        // Every pending state is a change under way; paused is stopped.
        let more = format!(
            "{base}{}{}{}{}{}",
            win_service("W3SVC", "start pending"),
            win_service("WinRM", "stop pending"),
            win_service("MSSQLSERVER", "continue pending"),
            win_service("Dhcp", "pause pending"),
            win_service("BITS", "paused"),
        );
        assert_eq!(
            read(&more, &["W3SVC", "WinRM", "MSSQLSERVER", "Dhcp", "BITS"]),
            Ok(vec![
                row("W3SVC", "start pending", Changing),
                row("WinRM", "stop pending", Changing),
                row("MSSQLSERVER", "continue pending", Changing),
                row("Dhcp", "pause pending", Changing),
                row("BITS", "paused", Stopped),
            ]),
            "{name}"
        );
    }
}

#[test]
fn service_names_match_as_operators_write_them() {
    // Review Focus 5: spaces after commas, a trailing comma.
    assert_eq!(
        parse_names(" nginx , PostgreSQL,"),
        names(&["nginx", "PostgreSQL"])
    );
    assert_eq!(parse_names("ssh,postgresql"), names(&["ssh", "postgresql"]));
    assert_eq!(parse_names(",, nginx.service ,"), names(&["nginx.service"]));
    assert!(parse_names("").is_empty());
    assert!(parse_names(" , ,").is_empty());

    let written = parse_names(" nginx , PostgreSQL,");
    let written: Vec<&str> = written.iter().map(String::as_str).collect();

    // Linux: `nginx` is `nginx.service`. systemd unit names are
    // case-sensitive, so `PostgreSQL` is not `postgresql.service`.
    let linux = fixture("node_linux_systemd.prom");
    assert_eq!(
        read(&linux, &written),
        Ok(vec![
            row("nginx.service", "activating", Changing),
            row("PostgreSQL", "not listed", Unlisted),
        ])
    );
    // A unit written in full matches as written.
    assert_eq!(
        read(&linux, &["nginx.service", "ssh.service"]),
        Ok(vec![
            row("nginx.service", "activating", Changing),
            row("ssh.service", "active", Running),
        ])
    );

    // Windows: `PostgreSQL` is `postgresql`, and `SPOOLER` is `Spooler`,
    // reported as the exporter spells them.
    let windows = fixture("windows_v031.prom");
    assert_eq!(
        read(&windows, &written),
        Ok(vec![
            row("nginx", "not listed", Unlisted),
            row("postgresql", "running", Running),
        ])
    );
    assert_eq!(
        read(&windows, &["SPOOLER"]),
        Ok(vec![row("Spooler", "stopped", Stopped)])
    );
}

#[test]
fn a_unit_with_no_state_at_one_is_not_running() {
    // node_exporter sets one state per unit; a scrape caught with none set
    // cannot be read as running, nor as stopped.
    let base = fixture("node_linux_systemd.prom");
    let limbo = format!("{base}{}", unit("cron.service", "none"));
    assert_eq!(
        read(&limbo, &["cron"]),
        Ok(vec![row("cron.service", "unknown", Changing)])
    );
}

#[test]
fn no_systemd_collector_is_unmeasured_saying_how_to_enable_it() {
    // node_exporter without --collector.systemd.
    assert_eq!(
        read(&fixture("node_linux.prom"), &["ssh"]),
        Err(LINUX_MISSING.to_string())
    );
    assert_eq!(
        read(&fixture("node_darwin.prom"), &["ssh"]),
        Err(DARWIN_MISSING.to_string())
    );
    let windows = without(&fixture("windows_v031.prom"), "windows_service_state");
    assert_eq!(
        read(&windows, &["postgresql"]),
        Err(WINDOWS_MISSING.to_string())
    );
}

/// A host target `db` whose exporter is `url`, with `service` as its
/// `[host.service]` table when given.
fn host(url: &str, service: Option<&str>) -> Target {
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
    if let Some(service) = service {
        tables.insert("service".to_string(), toml::from_str(service).unwrap());
    }
    t.settings.insert("host".into(), tables);
    t
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), the shared scraper, and `service` reading it.
struct Rig {
    server: TestServer,
    scraper: Arc<Scraper>,
    service: ServiceMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, service: &str) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let scraper = Arc::new(Scraper::new());
        let target = host(server.url("/metrics").as_str(), Some(service));
        Rig {
            service: ServiceMetric::new(scraper.clone()),
            server,
            scraper,
            target,
        }
    }

    /// One tick: the exporter scrapes afresh, then `service` probes.
    async fn tick(&self) -> Measurement {
        let url = self.server.url("/metrics");
        let _ = self
            .scraper
            .scrape_fresh(&self.target.id, &url, self.target.timeout)
            .await;
        self.service.probe(&self.target).await
    }
}

fn down(reason: &str) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(reason.to_string()),
    }
}

/// The (running, expected) samples, in that order.
fn counts(m: &Measurement) -> (f64, f64) {
    let names: Vec<&str> = m.samples.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["running", "expected"], "{:?}", m.samples);
    (m.samples[0].1, m.samples[1].1)
}

#[tokio::test]
async fn systemd_verdicts_through_probe() {
    let base = fixture("node_linux_systemd.prom");

    let rig = Rig::new(vec![prom(&base)], "names = \"ssh, postgresql, nginx\"").await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        down("postgresql.service is failed; nginx.service is activating")
    );
    assert_eq!(counts(&m), (1.0, 3.0));
    assert_eq!(m.latency, None);
    assert_eq!(
        rig.server.requests(),
        1,
        "service shares the exporter's scrape"
    );

    let rig = Rig::new(vec![prom(&base)], "names = \"ssh, nginx\"").await;
    let m = rig.tick().await;
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(counts(&m), (1.0, 2.0));

    let rig = Rig::new(vec![prom(&base)], "names = \"ssh\"").await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(counts(&m), (1.0, 1.0));
}

#[tokio::test]
async fn windows_verdicts_through_probe() {
    let base = fixture("windows_v031.prom");
    let rig = Rig::new(vec![prom(&base)], "names = \" spooler , PostgreSQL,\"").await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("Spooler is stopped"));
    assert_eq!(counts(&m), (1.0, 2.0));

    let rig = Rig::new(vec![prom(&base)], "names = \"PostgreSQL\"").await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(counts(&m), (1.0, 1.0));
}

#[tokio::test]
async fn an_unlisted_name_is_down_naming_it() {
    let linux = fixture("node_linux_systemd.prom");
    assert_eq!(
        read(&linux, &["ssh", "redis"]),
        Ok(vec![
            row("ssh.service", "active", Running),
            row("redis", "not listed", Unlisted),
        ])
    );
    let rig = Rig::new(vec![prom(&linux)], "names = \"ssh, redis\"").await;
    let m = rig.tick().await;
    assert_eq!(m.outcome, down("redis is not listed by the exporter"));
    assert_eq!(counts(&m), (1.0, 2.0));

    // Windows, and a Degraded service named alongside: every service not
    // running is in the reason, in the order the operator wrote them.
    let windows = format!(
        "{}{}",
        fixture("windows_v031.prom"),
        win_service("W3SVC", "start pending")
    );
    let rig = Rig::new(
        vec![prom(&windows)],
        "names = \"W3SVC, MSSQLSERVER, postgresql\"",
    )
    .await;
    let m = rig.tick().await;
    assert_eq!(
        m.outcome,
        down("W3SVC is start pending; MSSQLSERVER is not listed by the exporter")
    );
    assert_eq!(counts(&m), (1.0, 3.0));
}

#[tokio::test]
async fn no_systemd_collector_is_unmeasured_through_probe() {
    let unmeasured = |reason: &str| Outcome::Unmeasured {
        reason: reason.to_string(),
    };
    for (text, reason) in [
        (fixture("node_linux.prom"), LINUX_MISSING),
        (fixture("node_darwin.prom"), DARWIN_MISSING),
        (
            without(&fixture("windows_v031.prom"), "windows_service_state"),
            WINDOWS_MISSING,
        ),
        // nginx's endpoint named as the exporter: neither platform.
        (fixture("nginx_stub.prom"), NO_PLATFORM),
    ] {
        let rig = Rig::new(vec![prom(&text)], "names = \"ssh\"").await;
        let m = rig.tick().await;
        assert_eq!(m.outcome, unmeasured(reason));
        assert!(m.samples.is_empty(), "{reason}");
    }
}

#[tokio::test]
async fn a_failed_scrape_is_skipped() {
    let base = fixture("node_linux_systemd.prom");
    let rig = Rig::new(vec![status(503), prom(&base)], "names = \"ssh\"").await;

    let failed = rig.tick().await;
    assert_eq!(
        failed.outcome,
        Outcome::Skipped {
            reason: "no scrape: the exporter check reports why".into()
        },
        "the exporter check owns the outage"
    );
    assert!(failed.samples.is_empty());

    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
}

#[test]
fn no_names_means_not_applicable() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let service = metrics
        .iter()
        .find(|m| m.id() == "service")
        .expect("the plugin lists service");
    assert_eq!(
        service.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["running", "expected"]
    );
    assert_eq!(service.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    let url = "http://db.internal:9100/metrics";
    assert!(service.applies_to(&host(url, Some("names = \"ssh\""))));
    assert!(!service.applies_to(&host(url, None)), "no [host.service]");
    for table in ["names = \"\"", "names = \" , ,\"", "interval = \"1m\""] {
        assert!(!service.applies_to(&host(url, Some(table))), "{table}");
    }

    // Names without an exporter: nothing to read them from.
    let mut no_exporter = host(url, Some("names = \"ssh\""));
    no_exporter
        .settings
        .get_mut("host")
        .unwrap()
        .remove("exporter");
    assert!(!service.applies_to(&no_exporter));

    // Only a host target.
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host(url, Some("names = \"ssh\"")).settings;
    assert!(!service.applies_to(&url_target));
    let mut heartbeat = beacon_core::testing::sample_target();
    heartbeat.address = Address::Heartbeat {
        token: beacon_core::domain::HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA").unwrap(),
    };
    heartbeat.settings = host(url, Some("names = \"ssh\"")).settings;
    assert!(!service.applies_to(&heartbeat));

    // A mistyped table applies, so that `prepare` refuses it loudly
    // rather than the check silently not running.
    for table in ["name = \"ssh\"", "names = 5"] {
        assert!(service.applies_to(&host(url, Some(table))), "{table}");
    }
}

#[test]
fn prepare_rejects_a_malformed_table() {
    let service = ServiceMetric::new(Arc::new(Scraper::new()));
    let url = "http://db.internal:9100/metrics";
    assert!(service.prepare(&host(url, Some("names = \"ssh\""))).is_ok());
    assert!(service
        .prepare(&host(
            url,
            Some("names = \"ssh, nginx\"\ninterval = \"1m\"")
        ))
        .is_ok());

    for (table, key) in [
        ("name = \"ssh\"", "name"),
        ("names = 5", "names"),
        ("names = \"ssh\"\ninterval = 30", "interval"),
    ] {
        let err = service.prepare(&host(url, Some(table))).expect_err(table);
        assert!(
            err.0
                .starts_with("invalid [target.settings.host.service]: "),
            "{table}: {}",
            err.0
        );
        assert!(err.0.contains(key), "{table}: {}", err.0);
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

fn counted(running: f64, expected: f64) -> [(String, f64); 2] {
    [
        ("running".to_string(), running),
        ("expected".to_string(), expected),
    ]
}

#[tokio::test]
async fn the_describe_lines() {
    let base = fixture("node_linux_systemd.prom");
    let rig = Rig::new(vec![prom(&base)], "names = \"ssh, nginx\"").await;
    let describe = |change, reason: Option<&DownReason>, samples: &[(String, f64)]| {
        rig.service
            .describe(&rig.target, &facts(change, reason, samples))
    };

    // A Down alert carries its reason.
    let reason =
        DownReason::Check("postgresql.service is failed; nginx.service is activating".into());
    assert_eq!(
        describe(AlertChange::Down, Some(&reason), &counted(1.0, 3.0)),
        Some("db: postgresql.service is failed; nginx.service is activating".to_string())
    );

    // Before any probe, a Degraded alert cannot name the service.
    assert_eq!(
        describe(AlertChange::Degraded, None, &counted(1.0, 2.0)),
        Some("db: 1 of 2 services running".to_string())
    );
    assert_eq!(
        describe(AlertChange::Degraded, None, &[]),
        Some("db: a service is not running".to_string()),
        "no sample to quote"
    );

    // A Degraded alert's facts carry no DownReason: the service is the
    // last probe's.
    {
        let o = rig.tick().await.outcome;
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(
        describe(AlertChange::Degraded, None, &counted(1.0, 2.0)),
        Some("db: nginx.service is activating".to_string())
    );

    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            describe(change, None, &counted(2.0, 2.0)),
            Some("db: every service is running again".to_string())
        );
        assert_eq!(
            describe(change, None, &[]),
            Some("db: every service is running again".to_string())
        );
    }
    // Down to Degraded is a recovery, but not every service is running.
    assert_eq!(
        describe(AlertChange::Recovered, None, &counted(1.0, 2.0)),
        Some("db: 1 of 2 services running".to_string())
    );

    // Forgotten: the service is gone with the target.
    rig.service.forget(&rig.target.id);
    assert_eq!(
        describe(AlertChange::Degraded, None, &counted(1.0, 2.0)),
        Some("db: 1 of 2 services running".to_string())
    );
}
