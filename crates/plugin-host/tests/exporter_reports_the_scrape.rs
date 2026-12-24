#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `exporter` check owns the scrape (spec §4): Up with the scrape's
//! time and size when the exporter answers, Down with the transport kind
//! or with what was wrong with the reply, Degraded only over the
//! operator's `degraded_above`. Its `url` is the host checks' opt-in, and
//! `prepare` refuses one BEACON cannot use.
//!
//! Every probe runs against the crate's loopback `TestServer`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Metric, Plugin};
use beacon_plugin_host::metrics::exporter::ExporterMetric;
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{html, prom, TestServer};
use beacon_plugin_host::HostPlugin;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A host target named `db`, with `block` as its `[host.exporter]` table.
fn host(block: &str) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = beacon_core::domain::TargetId("db".into());
    t.name = "db".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("db.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let value: toml::Value = toml::from_str(block).unwrap();
    t.settings.insert(
        "host".into(),
        BTreeMap::from([("exporter".to_string(), value)]),
    );
    t
}

fn exporter_at(url: &url::Url, extra: &str) -> Target {
    host(&format!("url = \"{url}\"\n{extra}"))
}

fn metric() -> ExporterMetric {
    ExporterMetric::new(Arc::new(Scraper::new()))
}

fn sample(samples: &[(String, f64)], name: &str) -> Option<f64> {
    samples.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

#[tokio::test]
async fn an_answering_exporter_is_up_with_scrape_time_and_series() {
    let body = fixture("node_linux.prom");
    let series = Families::parse(&body).sample_count() as f64;
    let server = TestServer::start(move |_| prom(&body)).await;
    let target = exporter_at(&server.url("/metrics"), "");

    let m = metric().probe(&target).await;

    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    let latency = m.latency.expect("an answered scrape has a latency");
    let ms = sample(&m.samples, "scrape_ms").expect("scrape_ms");
    assert!(
        (ms - latency.as_secs_f64() * 1000.0).abs() < 1e-6,
        "scrape_ms {ms} is the latency {latency:?}"
    );
    assert_eq!(sample(&m.samples, "series"), Some(series));
    assert_eq!(m.samples.len(), 2, "{:?}", m.samples);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn an_html_reply_hints_at_metrics() {
    // Review Focus 1: the exporter's root, not its /metrics.
    let server = TestServer::start(|_| html("<html><body>Node Exporter</body></html>")).await;
    let target = exporter_at(&server.url("/"), "");

    let m = metric().probe(&target).await;

    let Outcome::Down {
        reason: DownReason::Check(text),
    } = &m.outcome
    else {
        panic!("expected Down with a check reason, got {:?}", m.outcome);
    };
    assert!(text.contains("not Prometheus text"), "{text}");
    assert!(text.contains("did you mean"), "{text}");
    assert!(text.ends_with("/metrics?"), "{text}");
    assert_eq!(m.latency, None);
    assert!(m.samples.is_empty());
}

#[tokio::test]
async fn a_stopped_exporter_is_down_connect_refused() {
    let server = TestServer::start(|_| prom("up 1\n")).await;
    let url = server.url("/metrics");
    server.stop().await;

    let m = metric().probe(&exporter_at(&url, "")).await;

    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::ConnectRefused
        }
    );
    assert!(m.samples.is_empty());
}

#[tokio::test]
async fn a_slow_exporter_is_degraded_over_its_limit() {
    let server = TestServer::start(|_| {
        std::thread::sleep(Duration::from_millis(300));
        prom("up 1\n")
    })
    .await;
    let url = server.url("/metrics");

    let slow = metric()
        .probe(&exporter_at(&url, "degraded_above = \"100ms\""))
        .await;
    {
        let o = slow.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!(slow.latency.unwrap() >= Duration::from_millis(300));
    assert!(sample(&slow.samples, "scrape_ms").unwrap() >= 300.0);
    assert_eq!(sample(&slow.samples, "series"), Some(1.0));

    let within = metric()
        .probe(&exporter_at(&url, "degraded_above = \"10s\""))
        .await;
    assert_eq!(within.outcome, Outcome::Up { status: 0 });

    let unset = metric().probe(&exporter_at(&url, "")).await;
    assert_eq!(
        unset.outcome,
        Outcome::Up { status: 0 },
        "never Degraded unless degraded_above is set"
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
    let metric = metric();
    let target = host("url = \"http://db.internal:9100/metrics\"");
    let refused = DownReason::ConnectRefused;

    assert_eq!(
        metric.describe(&target, &facts(AlertChange::Down, Some(&refused), &[])),
        Some("db: the exporter is not answering (connection refused)".to_string())
    );
    let bad = DownReason::Check("the exporter answered 503".into());
    assert_eq!(
        metric.describe(&target, &facts(AlertChange::Down, Some(&bad), &[])),
        Some("db: the exporter is not answering (the exporter answered 503)".to_string())
    );
    assert_eq!(
        metric.describe(&target, &facts(AlertChange::Recovered, None, &[])),
        Some("db: the exporter answers again".to_string())
    );
    let slow = [
        ("scrape_ms".to_string(), 2345.6),
        ("series".to_string(), 1204.0),
    ];
    assert_eq!(
        metric.describe(&target, &facts(AlertChange::Degraded, None, &slow)),
        Some("db: the exporter is slow (2346 ms)".to_string())
    );
    assert_eq!(
        metric.describe(&target, &facts(AlertChange::Improved, None, &[])),
        Some("db: the exporter is quick again".to_string())
    );
}

#[test]
fn prepare_rejects_a_bad_url_and_a_malformed_table() {
    let metric = metric();
    let good = host(
        "url = \"http://db.internal:9100/metrics\"\ninterval = \"1m\"\ndegraded_above = \"2s\"",
    );
    assert!(metric.prepare(&good).is_ok());

    // Review Focus 1: no scheme.
    let err = metric
        .prepare(&host("url = \"db.internal:9100\""))
        .expect_err("no scheme");
    assert_eq!(err.0, "exporter url must start with http:// or https://");

    let err = metric
        .prepare(&host(
            "url = \"http://admin:hunter2@db.internal:9100/metrics\"",
        ))
        .expect_err("credentials");
    assert_eq!(err.0, "exporter url must not carry a username or password");

    // A typo'd key would otherwise leave the operator's setting unread.
    let err = metric
        .prepare(&host(
            "url = \"http://db.internal:9100/metrics\"\ndegraded_abve = \"2s\"",
        ))
        .expect_err("an unknown key");
    assert!(
        err.0
            .starts_with("invalid [target.settings.host.exporter]: "),
        "{}",
        err.0
    );

    let err = metric
        .prepare(&host(
            "url = \"http://db.internal:9100/metrics\"\ninterval = 5",
        ))
        .expect_err("a number, not a duration");
    assert!(err.0.contains("host.exporter"), "{}", err.0);

    let err = metric.prepare(&host("url = 9100")).expect_err("not text");
    assert!(err.0.contains("host.exporter"), "{}", err.0);
}

#[test]
fn the_plugin_lists_exporter() {
    let plugin = HostPlugin::new();
    assert_eq!(plugin.id(), "host");
    let metrics = plugin.metrics();
    let ids: Vec<&str> = metrics.iter().map(|m| m.id()).collect();
    assert_eq!(
        ids,
        vec![
            "exporter",
            "cpu",
            "memory",
            "disk_space",
            "disk_io",
            "service",
            "traffic"
        ]
    );
    let exporter = &metrics[0];
    assert_eq!(
        exporter
            .samples()
            .iter()
            .map(|s| s.name)
            .collect::<Vec<_>>(),
        ["scrape_ms", "series"]
    );
    assert_eq!(exporter.interval(), Duration::from_secs(30));
    assert!(plugin.intelligence().is_empty());
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());

    // The same instances on every call, so `forget` reaches the scraper.
    assert!(Arc::ptr_eq(&metrics[0], &plugin.metrics()[0]));

    // The url is the opt-in.
    assert!(exporter.applies_to(&host("url = \"http://db.internal:9100/metrics\"")));
    assert!(!exporter.applies_to(&host("interval = \"1m\"")));
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host("url = \"http://db.internal:9100/metrics\"").settings;
    assert!(!exporter.applies_to(&url_target), "only a host target");
}

#[tokio::test]
async fn forget_drops_the_targets_scrape() {
    let body = fixture("node_linux.prom");
    let server = TestServer::start(move |_| prom(&body)).await;
    let scraper = Arc::new(Scraper::new());
    let metric = ExporterMetric::new(scraper.clone());
    let target = exporter_at(&server.url("/metrics"), "");

    assert!(metric.probe(&target).await.outcome.is_success());
    let long = Duration::from_secs(60);
    let url = server.url("/metrics");
    scraper
        .scrape_recent(&target.id, &url, target.timeout, long)
        .await
        .unwrap();
    assert_eq!(
        server.requests(),
        1,
        "the reader shares the exporter's scrape"
    );

    metric.forget(&target.id);
    scraper
        .scrape_recent(&target.id, &url, target.timeout, long)
        .await
        .unwrap();
    assert_eq!(server.requests(), 2, "forgotten, so scraped afresh");
}
