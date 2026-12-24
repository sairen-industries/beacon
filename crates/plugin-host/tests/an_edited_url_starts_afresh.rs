#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An edit that changes what a target scrapes starts its counters and its
//! forecast afresh (spec §4, §5): the target keeps its name, and so its
//! id, across the edit, but a reading from the old URL says nothing about
//! the new one. Repointing `exporter.url` from host A to host B must not
//! pair A's CPU or disk counters with B's, nor fit one line through A's
//! and then B's free space on a mount both call `/`, which would forecast
//! a disk filling that is not. `traffic` starts afresh on a new URL, and
//! on a new counter or status label, since those change what it sums.
//!
//! Each test runs the target against one loopback server, then edits it to
//! point at another (or to read another counter) and probes again, as the
//! supervisor's re-spawned task does: the metric instance, and whatever it
//! holds, is the same one.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, Outcome, Target, TargetId};
use beacon_core::plugin::{Measurement, Metric};
use beacon_plugin_host::metrics::cpu::CpuMetric;
use beacon_plugin_host::metrics::disk_io::DiskIoMetric;
use beacon_plugin_host::metrics::disk_space::DiskSpaceMetric;
use beacon_plugin_host::metrics::traffic::TrafficMetric;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, TestServer};
use chrono::{TimeDelta, Utc};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// `text` with `by` added to every sample of `family`, so host B's
/// counters are all ahead of host A's and no pair reads as a reset.
fn ahead(text: &str, family: &str, by: f64) -> String {
    let mut found = false;
    let mut out = String::new();
    for line in text.lines() {
        match line.rsplit_once(' ') {
            Some((series, value)) if !line.starts_with('#') && series.starts_with(family) => {
                let v: f64 = value.parse().unwrap();
                out.push_str(&format!("{series} {}\n", v + by));
                found = true;
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    assert!(found, "no {family} to move");
    out
}

/// A server answering every scrape with `body`.
async fn serve(body: String) -> TestServer {
    serve_in_turn(vec![body]).await
}

/// A server answering scrape `i` with `bodies[i]` (the last one after that).
async fn serve_in_turn(bodies: Vec<String>) -> TestServer {
    let replies: Vec<Vec<u8>> = bodies.iter().map(|b| prom(b)).collect();
    let next = AtomicUsize::new(0);
    TestServer::start(move |_| {
        let i = next.fetch_add(1, Ordering::SeqCst);
        replies[i.min(replies.len() - 1)].clone()
    })
    .await
}

/// The host target `db`, with `tables` as its `[host.*]` settings.
fn host(tables: &[(&str, String)]) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("db".into());
    t.name = "db".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("db.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let mut settings = BTreeMap::new();
    for (metric, table) in tables {
        settings.insert(metric.to_string(), toml::from_str(table).unwrap());
    }
    t.settings.insert("host".into(), settings);
    t
}

/// The host target `db` scraping `server`'s exporter.
fn exporter_on(server: &TestServer) -> Target {
    host(&[("exporter", format!("url = \"{}\"", server.url("/metrics")))])
}

/// One tick: the exporter scrapes afresh, then `metric` probes.
async fn tick(
    scraper: &Scraper,
    metric: &dyn Metric,
    target: &Target,
    server: &TestServer,
) -> Measurement {
    let _ = scraper
        .scrape_fresh(&target.id, &server.url("/metrics"), target.timeout)
        .await;
    metric.probe(target).await
}

fn waiting() -> Outcome {
    Outcome::Skipped {
        reason: "waiting for a second sample".to_string(),
    }
}

#[tokio::test]
async fn an_edited_exporter_url_makes_cpu_wait() {
    let base = fixture("node_linux.prom");
    let a = serve(base.clone()).await;
    // Host B's counters run ahead of A's, and move on by B's second scrape.
    let b_first = ahead(&base, "node_cpu_seconds_total", 1000.0);
    let b_second = ahead(&b_first, "node_cpu_seconds_total", 10.0);
    let b = serve_in_turn(vec![b_first, b_second]).await;
    let scraper = Arc::new(Scraper::new());
    let cpu = CpuMetric::new(scraper.clone());

    let on_a = exporter_on(&a);
    assert_eq!(tick(&scraper, &cpu, &on_a, &a).await.outcome, waiting());

    // The operator repoints the exporter at host B: B's counters are no
    // second sample of A's.
    let on_b = exporter_on(&b);
    let edited = tick(&scraper, &cpu, &on_b, &b).await;
    assert_eq!(edited.outcome, waiting(), "{edited:?}");
    assert!(edited.samples.is_empty(), "{:?}", edited.samples);

    // B's next scrape pairs with B's first.
    let judged = tick(&scraper, &cpu, &on_b, &b).await;
    assert!(
        matches!(
            judged.outcome,
            Outcome::Up { .. } | Outcome::Degraded { .. }
        ),
        "{judged:?}"
    );
}

#[tokio::test]
async fn an_edited_exporter_url_makes_disk_io_wait() {
    let base = fixture("node_linux.prom");
    let a = serve(base.clone()).await;
    let b = serve(ahead(&base, "node_disk_io_time_seconds_total", 1000.0)).await;
    let scraper = Arc::new(Scraper::new());
    let disk_io = DiskIoMetric::new(scraper.clone());

    let on_a = exporter_on(&a);
    assert_eq!(tick(&scraper, &disk_io, &on_a, &a).await.outcome, waiting());

    let on_b = exporter_on(&b);
    let edited = tick(&scraper, &disk_io, &on_b, &b).await;
    assert_eq!(edited.outcome, waiting(), "{edited:?}");
    assert!(edited.samples.is_empty(), "{:?}", edited.samples);
}

/// A traffic target reading `counter` from `server`.
fn traffic_on(server: &TestServer, counter: &str) -> Target {
    host(&[(
        "traffic",
        format!(
            "url = \"{}\"\ncounter = \"{counter}\"",
            server.url("/metrics")
        ),
    )])
}

#[tokio::test]
async fn an_edited_traffic_url_makes_traffic_wait() {
    // Two apps, the second far busier.
    let base = fixture("promhttp_app.prom");
    let a = serve(base.clone()).await;
    let b = serve(ahead(&base, "http_requests_total", 50_000.0)).await;
    let scraper = Arc::new(Scraper::new());
    let traffic = TrafficMetric::new(scraper.clone());

    let counter = "http_requests_total";
    assert_eq!(
        traffic.probe(&traffic_on(&a, counter)).await.outcome,
        waiting()
    );
    let edited = traffic.probe(&traffic_on(&b, counter)).await;
    assert_eq!(edited.outcome, waiting(), "{edited:?}");
    assert!(edited.samples.is_empty(), "{:?}", edited.samples);
}

#[tokio::test]
async fn an_edited_traffic_counter_makes_traffic_wait() {
    // One endpoint carrying two request counters; the operator switches
    // traffic from one to the other.
    let two = serve(
        "# TYPE http_requests_total counter\n\
         http_requests_total{code=\"200\"} 100\n\
         # TYPE app_requests_total counter\n\
         app_requests_total{code=\"200\"} 90000\n\
         app_requests_total{code=\"500\"} 9000\n"
            .to_string(),
    )
    .await;
    let scraper = Arc::new(Scraper::new());
    let traffic = TrafficMetric::new(scraper.clone());

    assert_eq!(
        traffic
            .probe(&traffic_on(&two, "http_requests_total"))
            .await
            .outcome,
        waiting()
    );
    let recounted = traffic.probe(&traffic_on(&two, "app_requests_total")).await;
    assert_eq!(recounted.outcome, waiting(), "{recounted:?}");
    assert!(recounted.samples.is_empty(), "{:?}", recounted.samples);
}

#[tokio::test]
async fn an_edited_exporter_url_starts_the_forecast_empty() {
    // Host A's / held 400 GiB free, flat, for the last hour. The operator
    // repoints the exporter at host B, whose / has 20 GiB free of 50
    // (60%): a line through A's points then B's would say / fills within
    // the hour, which nothing in B's own readings shows.
    let a_url = "http://a.invalid:9100/metrics";
    let b = serve(fixture("node_linux.prom")).await;
    let scraper = Arc::new(Scraper::new());
    let disk = DiskSpaceMetric::new(scraper.clone());
    let id = TargetId("db".into());
    let now = Utc::now();
    for i in 0..13 {
        disk.history().add(
            &id,
            a_url,
            "/",
            now - TimeDelta::minutes(64 - 5 * i),
            400.0 * GIB,
        );
    }

    // /var (88%) stays under degraded_above = 90, so only a forecast
    // could make it Degraded.
    let mut on_b = exporter_on(&b);
    on_b.settings.get_mut("host").unwrap().insert(
        "disk_space".into(),
        toml::from_str("degraded_above = 90").unwrap(),
    );
    let m = tick(&scraper, &disk, &on_b, &b).await;
    assert_eq!(m.outcome, Outcome::Up { status: 0 }, "{m:?}");
    assert!(
        !m.samples.iter().any(|(n, _)| n == "hours_to_full"),
        "no forecast from host A's points: {:?}",
        m.samples
    );
}
