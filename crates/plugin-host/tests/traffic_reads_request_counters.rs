#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `traffic` check reads an app's or nginx's request counter from its
//! own URL (spec §4–§5): the request rate between two scrapes, and the
//! share of those requests that failed with 5xx, when the series carry a
//! status label and there were enough requests to judge. A first sample
//! and a counter reset are Skipped. A failed scrape of its own URL is
//! traffic's outage (Down), but when the URL is the exporter's, the
//! `exporter` check owns it and traffic is Skipped. A counter the scrape
//! does not carry is Unmeasured, naming it.
//!
//! The pure functions run on fixture text whose counters a helper bumps,
//! with the time between scrapes given as an argument. Probes run against
//! the crate's loopback `TestServer`, serving one body per scrape in turn.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Address, DownReason, HeartbeatToken, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, Plugin};
use beacon_plugin_host::metrics::traffic::{counts, verdict, Counts, TrafficConfig, TrafficMetric};
use beacon_plugin_host::parse::Families;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;

const PROMHTTP: &str = "http_requests_total{";
const OTEL: &str = "http_server_request_duration_seconds_count{";
const OTEL_COUNTER: &str = "http_server_request_duration_seconds_count";
const OTEL_LABEL: &str = "http_response_status_code";

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn families(text: &str) -> Families {
    Families::parse(text)
}

/// `text` with `by` added to the one sample line that starts with
/// `series` and contains `needle`. None or several such lines panic, so a
/// typo cannot pass as "no change".
fn add(text: &str, series: &str, needle: &str, by: f64) -> String {
    let mut found = 0;
    let mut out = String::new();
    for line in text.lines() {
        let mut line = line.to_string();
        if !line.starts_with('#') && line.starts_with(series) && line.contains(needle) {
            let (name, value) = line.rsplit_once(' ').unwrap();
            let v: f64 = value.parse().unwrap();
            line = format!("{name} {}", v + by);
            found += 1;
        }
        out.push_str(&line);
        out.push('\n');
    }
    assert_eq!(found, 1, "{series}…{needle} matched {found} lines");
    out
}

/// promhttp's series with `code` and `method`.
fn code(text: &str, code: &str, method: &str, by: f64) -> String {
    add(
        text,
        PROMHTTP,
        &format!("code=\"{code}\",method=\"{method}\""),
        by,
    )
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

fn config(table: &str) -> TrafficConfig {
    toml::from_str(table).unwrap()
}

fn read(text: &str, cfg: &TrafficConfig) -> Counts {
    counts(&families(text), &cfg.counter, &cfg.status_label).unwrap()
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-6
}

fn down(reason: &str) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(reason.to_string()),
    }
}

fn skipped(reason: &str) -> Outcome {
    Outcome::Skipped {
        reason: reason.to_string(),
    }
}

/// The sample `name`, if the measurement carries it.
fn sample(m: &Measurement, name: &str) -> Option<f64> {
    m.samples.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

/// The samples' names, in order.
fn names(m: &Measurement) -> Vec<&str> {
    m.samples.iter().map(|(n, _)| n.as_str()).collect()
}

#[test]
fn promhttp_rates_and_errors() {
    let base = fixture("promhttp_app.prom");
    let cfg = TrafficConfig::default();
    assert_eq!(cfg.counter, "http_requests_total");
    assert_eq!(cfg.status_label, "code");

    // 18234 + 1523 + 311 + 42 + 17, of which 42 + 17 are 5xx; the scrape
    // handler's own counter (promhttp_metric_handler_requests_total) is
    // another family and is not counted.
    let prev = read(&base, &cfg);
    assert_eq!(
        prev,
        Counts {
            total: 20127.0,
            errors: 59.0,
            labelled: true
        }
    );

    // 100 requests in 10s, 10 of them 5xx (a 404 is not a server error).
    let next = code(&base, "200", "get", 85.0);
    let next = code(&next, "404", "get", 5.0);
    let next = code(&next, "500", "post", 6.0);
    let next = code(&next, "503", "get", 4.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(10), &cfg);
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(names(&m), vec!["requests_per_s", "error_pct"]);
    assert!(close(sample(&m, "requests_per_s").unwrap(), 10.0), "{m:?}");
    assert!(close(sample(&m, "error_pct").unwrap(), 10.0), "{m:?}");
    assert_eq!(m.latency, None);

    // 60 of 100: Down at the default 50%, the reason counting them.
    let next = code(&base, "200", "get", 40.0);
    let next = code(&next, "503", "get", 60.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(20), &cfg);
    assert_eq!(
        m.outcome,
        down("60.0% of requests failed with 5xx (60 of 100)")
    );
    assert!(close(sample(&m, "requests_per_s").unwrap(), 5.0), "{m:?}");
    assert!(close(sample(&m, "error_pct").unwrap(), 60.0), "{m:?}");

    // 2 of 100: Up, with the error share still reported.
    let next = code(&base, "200", "get", 98.0);
    let next = code(&next, "500", "post", 2.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(10), &cfg);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert!(close(sample(&m, "error_pct").unwrap(), 2.0), "{m:?}");

    // The thresholds are inclusive: 5 of 100 is Degraded, 50 is Down.
    let next = code(&base, "200", "get", 95.0);
    let next = code(&next, "500", "post", 5.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(10), &cfg);
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let next = code(&base, "200", "get", 50.0);
    let next = code(&next, "500", "post", 50.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(10), &cfg);
    assert_eq!(
        m.outcome,
        down("50.0% of requests failed with 5xx (50 of 100)")
    );

    // The operator's thresholds.
    let strict = config("error_degraded_pct = 1\nerror_down_pct = 3");
    let next = code(&base, "200", "get", 98.0);
    let next = code(&next, "500", "post", 2.0);
    let m = verdict(&prev, &read(&next, &strict), secs(10), &strict);
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    let next = code(&base, "200", "get", 97.0);
    let next = code(&next, "500", "post", 3.0);
    let m = verdict(&prev, &read(&next, &strict), secs(10), &strict);
    assert_eq!(
        m.outcome,
        down("3.0% of requests failed with 5xx (3 of 100)")
    );
}

#[test]
fn nginx_stub_status_is_rate_only_and_up() {
    // stub_status has no status codes: a rate, never an error verdict.
    let base = fixture("nginx_stub.prom");
    let cfg = config("counter = \"nginx_http_requests_total\"");
    let prev = read(&base, &cfg);
    assert_eq!(
        prev,
        Counts {
            total: 312457.0,
            errors: 0.0,
            labelled: false
        }
    );
    let next = add(&base, "nginx_http_requests_total ", "", 600.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(60), &cfg);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);
    assert!(close(sample(&m, "requests_per_s").unwrap(), 10.0), "{m:?}");
}

#[test]
fn otel_counter_and_label() {
    let base = fixture("otel_app.prom");
    let cfg = config(&format!(
        "counter = \"{OTEL_COUNTER}\"\nstatus_label = \"{OTEL_LABEL}\""
    ));
    let prev = read(&base, &cfg);
    assert_eq!(
        prev,
        Counts {
            total: 1377.0,
            errors: 15.0,
            labelled: true
        }
    );

    // 50 of 100 in 25s: Down at the default 50%.
    let next = add(&base, OTEL, &format!("{OTEL_LABEL}=\"200\""), 50.0);
    let next = add(&next, OTEL, &format!("{OTEL_LABEL}=\"500\""), 50.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(25), &cfg);
    assert_eq!(
        m.outcome,
        down("50.0% of requests failed with 5xx (50 of 100)")
    );
    assert!(close(sample(&m, "requests_per_s").unwrap(), 4.0), "{m:?}");

    // The counter with the default label: no series carries `code`, so
    // there is a rate and no error verdict.
    let unlabelled = config(&format!("counter = \"{OTEL_COUNTER}\""));
    let prev = read(&base, &unlabelled);
    assert_eq!(
        prev,
        Counts {
            total: 1377.0,
            errors: 0.0,
            labelled: false
        }
    );
    let m = verdict(&prev, &read(&next, &unlabelled), secs(25), &unlabelled);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);
}

#[test]
fn a_custom_status_label() {
    // An app labelling its counter `status`, with NGINX Plus's `5xx`
    // class alongside the numeric codes: both start with 5.
    let base: String = fixture("promhttp_app.prom").replace("{code=\"", "{status=\"")
        + "http_requests_total{status=\"5xx\",method=\"get\"} 7\n";
    let cfg = config("status_label = \"status\"");
    let prev = read(&base, &cfg);
    assert_eq!(
        prev,
        Counts {
            total: 20134.0,
            errors: 66.0,
            labelled: true
        }
    );
    let next = add(&base, PROMHTTP, "status=\"200\",method=\"get\"", 90.0);
    let next = add(&next, PROMHTTP, "status=\"5xx\"", 10.0);
    let m = verdict(&prev, &read(&next, &cfg), secs(10), &cfg);
    {
        let o = m.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert!(close(sample(&m, "error_pct").unwrap(), 10.0), "{m:?}");

    // With the default label `code`, the same counter has no status.
    let default = TrafficConfig::default();
    let prev = read(&base, &default);
    assert_eq!(
        prev,
        Counts {
            total: 20134.0,
            errors: 0.0,
            labelled: false
        }
    );
    let m = verdict(&prev, &read(&next, &default), secs(10), &default);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);
}

#[test]
fn a_label_that_appears_between_scrapes_gives_no_error_verdict() {
    // An app redeployed with a status label: the scrape before had none,
    // so its error count is not comparable; judge from the next pair.
    let cfg = TrafficConfig::default();
    let prev = Counts {
        total: 1000.0,
        errors: 0.0,
        labelled: false,
    };
    let cur = Counts {
        total: 1100.0,
        errors: 90.0,
        labelled: true,
    };
    let m = verdict(&prev, &cur, secs(10), &cfg);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);
    assert!(close(sample(&m, "requests_per_s").unwrap(), 10.0), "{m:?}");
}

#[test]
fn too_few_requests_give_no_error_verdict() {
    let cfg = TrafficConfig::default();
    assert_eq!(cfg.min_requests, 20);
    let prev = Counts {
        total: 500.0,
        errors: 10.0,
        labelled: true,
    };

    // 19 requests, every one a 5xx: too few to judge.
    let few = Counts {
        total: 519.0,
        errors: 29.0,
        labelled: true,
    };
    let m = verdict(&prev, &few, secs(30), &cfg);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);

    // 20 is enough.
    let enough = Counts {
        total: 520.0,
        errors: 30.0,
        labelled: true,
    };
    let m = verdict(&prev, &enough, secs(30), &cfg);
    assert_eq!(
        m.outcome,
        down("100.0% of requests failed with 5xx (20 of 20)")
    );

    // The operator's minimum.
    let quiet = config("min_requests = 200");
    let hundred = Counts {
        total: 600.0,
        errors: 110.0,
        labelled: true,
    };
    let m = verdict(&prev, &hundred, secs(30), &quiet);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(names(&m), vec!["requests_per_s"]);

    // No requests at all: a rate of zero, and Up.
    let m = verdict(&prev, &prev, secs(30), &cfg);
    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(sample(&m, "requests_per_s"), Some(0.0));
}

#[test]
fn a_traffic_counter_reset_is_skipped() {
    // Review Focus 2: the app restarted and its counters began again.
    let base = fixture("promhttp_app.prom");
    let cfg = TrafficConfig::default();
    let prev = read(&base, &cfg);
    let restarted = scale(&base, "http_requests_total", 0.001);
    let m = verdict(&prev, &read(&restarted, &cfg), secs(30), &cfg);
    assert_eq!(
        m.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(m.samples.is_empty());

    // The 5xx count went back while the total climbed: a reset too,
    // never a negative error share.
    let cur = Counts {
        total: prev.total + 100.0,
        errors: prev.errors - 50.0,
        labelled: true,
    };
    let m = verdict(&prev, &cur, secs(30), &cfg);
    assert_eq!(
        m.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(m.samples.is_empty());

    // More new 5xx than new requests: every 5xx series is in the total
    // too, so a non-5xx series went down or vanished (a partial reset, a
    // deleted series, another replica behind a load balancer). The share
    // would be impossible, so the pair is a reset, never "100% failed".
    let cur = Counts {
        total: 1050.0,
        errors: 100.0,
        labelled: true,
    };
    let prev_pair = Counts {
        total: 1000.0,
        errors: 10.0,
        labelled: true,
    };
    let m = verdict(&prev_pair, &cur, secs(30), &cfg);
    assert_eq!(
        m.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(m.samples.is_empty());

    // The same from real-shaped text: 200/get went back by 40 while
    // 503/get climbed by 90.
    let partial = code(&code(&base, "200", "get", -40.0), "503", "get", 90.0);
    let m = verdict(&prev, &read(&partial, &cfg), secs(30), &cfg);
    assert_eq!(
        m.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(m.samples.is_empty());

    // Too few requests to judge the share changes nothing: the pair is
    // still inconsistent, so its rate is not reported either.
    let quiet = config("min_requests = 1000");
    let m = verdict(&prev_pair, &cur, secs(30), &quiet);
    assert_eq!(
        m.outcome,
        skipped("counter reset; waiting for a second sample")
    );
    assert!(m.samples.is_empty());

    // No time between the two: nothing to judge yet.
    let later = code(&base, "200", "get", 100.0);
    let m = verdict(&prev, &read(&later, &cfg), Duration::ZERO, &cfg);
    assert_eq!(m.outcome, skipped("waiting for a second sample"));
    assert!(m.samples.is_empty());
}

#[test]
fn a_missing_counter_is_unmeasured_naming_it() {
    let otel = families(&fixture("otel_app.prom"));
    assert_eq!(
        counts(&otel, "http_requests_total", "code"),
        Err("no http_requests_total in the scrape: set traffic's counter".to_string())
    );
    let nginx = families(&fixture("nginx_stub.prom"));
    assert_eq!(
        counts(&nginx, "http_requests_total", "code"),
        Err("no http_requests_total in the scrape: set traffic's counter".to_string())
    );
}

/// A host target `app`, with `traffic` as its `[host.traffic]` table and
/// `exporter` as its exporter URL when given.
fn host(traffic: Option<&str>, exporter: Option<&str>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("app".into());
    t.name = "app".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("app.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let mut tables = BTreeMap::new();
    if let Some(url) = exporter {
        tables.insert(
            "exporter".to_string(),
            toml::from_str(&format!("url = \"{url}\"")).unwrap(),
        );
    }
    if let Some(traffic) = traffic {
        tables.insert("traffic".to_string(), toml::from_str(traffic).unwrap());
    }
    if !tables.is_empty() {
        t.settings.insert("host".into(), tables);
    }
    t
}

/// A `[host.traffic]` table naming `url`, plus `extra` lines.
fn traffic_at(url: &str, extra: &str) -> String {
    format!("url = \"{url}\"\n{extra}")
}

/// A server answering scrape `i` with `replies[i]` (the last one after
/// that), and `traffic` reading it.
struct Rig {
    server: TestServer,
    traffic: TrafficMetric,
    target: Target,
}

impl Rig {
    async fn new(replies: Vec<Vec<u8>>, extra: &str) -> Rig {
        let next = Arc::new(AtomicUsize::new(0));
        let server = TestServer::start(move |_| {
            let i = next.fetch_add(1, Ordering::SeqCst);
            replies[i.min(replies.len() - 1)].clone()
        })
        .await;
        let target = host(
            Some(&traffic_at(server.url("/metrics").as_str(), extra)),
            None,
        );
        Rig {
            traffic: TrafficMetric::new(Arc::new(Scraper::new())),
            server,
            target,
        }
    }

    async fn tick(&self) -> Measurement {
        self.traffic.probe(&self.target).await
    }
}

#[tokio::test]
async fn promhttp_through_probe() {
    let base = fixture("promhttp_app.prom");
    let next = code(&base, "200", "get", 90.0);
    let next = code(&next, "500", "post", 10.0);
    let rig = Rig::new(vec![prom(&base), prom(&next)], "").await;

    let first = rig.tick().await;
    assert_eq!(first.outcome, skipped("waiting for a second sample"));
    assert!(first.samples.is_empty());

    let second = rig.tick().await;
    {
        let o = second.outcome.clone();
        assert!(
            matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if !r.is_empty()),
            "{o:?}"
        );
    }
    assert_eq!(names(&second), vec!["requests_per_s", "error_pct"]);
    assert!(sample(&second, "requests_per_s").unwrap() > 0.0);
    assert!(close(sample(&second, "error_pct").unwrap(), 10.0));
    assert_eq!(rig.server.requests(), 2, "one scrape a tick");
}

#[tokio::test]
async fn a_traffic_counter_reset_through_probe_is_skipped_then_judged_afresh() {
    let base = fixture("promhttp_app.prom");
    let s1 = code(&base, "200", "get", 100.0);
    let restarted = scale(&s1, "http_requests_total", 0.001);
    let after = code(&restarted, "200", "get", 40.0);
    let after = code(&after, "503", "get", 60.0);
    let rig = Rig::new(
        vec![prom(&base), prom(&s1), prom(&restarted), prom(&after)],
        "",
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
    assert_eq!(
        judged.outcome,
        down("60.0% of requests failed with 5xx (60 of 100)")
    );
}

#[tokio::test]
async fn own_url_down_is_down_but_the_exporter_url_is_skipped() {
    // Its own URL, stopped: traffic's outage, reported as the exporter
    // check would report its own.
    let stopped = TestServer::start(|_| prom("up 1\n")).await;
    let url = stopped.url("/metrics");
    stopped.stop().await;
    let traffic = TrafficMetric::new(Arc::new(Scraper::new()));
    let m = traffic
        .probe(&host(Some(&traffic_at(url.as_str(), "")), None))
        .await;
    assert_eq!(
        m.outcome,
        Outcome::Down {
            reason: DownReason::ConnectRefused
        }
    );
    assert!(m.samples.is_empty());

    // Its own URL answering 503: Down with the check's reason, naming
    // traffic's metrics URL, not the exporter, which may be fine: the
    // headline must point the operator at the app.
    let failing = TestServer::start(|_| status(503)).await;
    let url = failing.url("/metrics");
    let m = traffic
        .probe(&host(
            Some(&traffic_at(url.as_str(), "")),
            Some("http://db.internal:9100/metrics"),
        ))
        .await;
    assert_eq!(m.outcome, down("the metrics URL answered 503"));
    assert!(m.samples.is_empty());

    // The same URL as the exporter's: the exporter check reports it, so
    // one cause pages once. Compared after parsing, so a different case
    // of scheme or host is still the same URL.
    let shouting = url.as_str().replace("http://", "HTTP://");
    for traffic_url in [url.as_str(), shouting.as_str()] {
        let m = traffic
            .probe(&host(
                Some(&traffic_at(traffic_url, "")),
                Some(url.as_str()),
            ))
            .await;
        assert_eq!(
            m.outcome,
            skipped("no scrape: the exporter check reports why"),
            "{traffic_url}"
        );
        assert!(m.samples.is_empty());
    }
}

#[tokio::test]
async fn a_failed_scrape_restarts_the_pair() {
    let base = fixture("promhttp_app.prom");
    let s1 = code(&base, "200", "get", 100.0);
    let s2 = code(&s1, "503", "get", 500.0);
    let s3 = code(&s2, "200", "get", 100.0);
    let rig = Rig::new(
        vec![prom(&base), prom(&s1), status(503), prom(&s2), prom(&s3)],
        "",
    )
    .await;

    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });
    assert!(matches!(
        rig.tick().await.outcome,
        Outcome::Down {
            reason: DownReason::Check(_)
        }
    ));
    // Not judged against s1 (500 errors since): the pair starts again.
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample")
    );
    let again = rig.tick().await;
    assert_eq!(again.outcome, Outcome::Up { status: 0 });
    assert!(close(sample(&again, "error_pct").unwrap(), 0.0));
}

#[tokio::test]
async fn a_missing_counter_is_unmeasured_through_probe() {
    let rig = Rig::new(
        vec![prom(&fixture("promhttp_app.prom"))],
        "counter = \"http_request_total\"",
    )
    .await;
    assert_eq!(
        rig.tick().await.outcome,
        Outcome::Unmeasured {
            reason: "no http_request_total in the scrape: set traffic's counter".into()
        }
    );
}

#[tokio::test]
async fn forget_drops_the_reading() {
    let base = fixture("promhttp_app.prom");
    let s1 = code(&base, "200", "get", 100.0);
    let s2 = code(&s1, "200", "get", 100.0);
    let rig = Rig::new(vec![prom(&base), prom(&s1), prom(&s2)], "").await;
    rig.tick().await;
    assert_eq!(rig.tick().await.outcome, Outcome::Up { status: 0 });

    rig.traffic.forget(&rig.target.id);
    assert_eq!(
        rig.tick().await.outcome,
        skipped("waiting for a second sample"),
        "forgotten: a first sample again"
    );
}

#[test]
fn applies_only_with_a_traffic_url() {
    let traffic = TrafficMetric::new(Arc::new(Scraper::new()));
    let table = "url = \"http://app.internal:8080/metrics\"";

    // Its own opt-in: no exporter needed.
    assert!(traffic.applies_to(&host(Some(table), None)));
    assert!(traffic.applies_to(&host(Some(table), Some("http://app.internal:9100/metrics"))));

    assert!(!traffic.applies_to(&host(None, None)), "no host settings");
    assert!(
        !traffic.applies_to(&host(None, Some("http://app.internal:9100/metrics"))),
        "an exporter alone does not turn traffic on"
    );
    assert!(
        !traffic.applies_to(&host(Some("interval = \"1m\""), None)),
        "a table without a url has not opted in"
    );

    // Only a host target.
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host(Some(table), None).settings;
    assert!(!traffic.applies_to(&url_target));
    let mut heartbeat = beacon_core::testing::sample_target();
    heartbeat.address = Address::Heartbeat {
        token: HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA").unwrap(),
    };
    heartbeat.settings = host(Some(table), None).settings;
    assert!(!traffic.applies_to(&heartbeat));

    // A url set but mistyped, or a bare value where the table belongs,
    // applies, so that `prepare` refuses it loudly rather than traffic
    // silently not running.
    assert!(traffic.applies_to(&host(Some("url = \"app.internal:8080/metrics\""), None)));
    let mut bare = host(None, None);
    bare.settings.insert(
        "host".into(),
        BTreeMap::from([(
            "traffic".to_string(),
            toml::Value::String("http://app.internal:8080/metrics".into()),
        )]),
    );
    assert!(traffic.applies_to(&bare));
    assert!(traffic.prepare(&bare).is_err());
}

#[test]
fn the_plugin_lists_traffic() {
    let plugin = HostPlugin::new();
    let metrics = plugin.metrics();
    let traffic = metrics
        .iter()
        .find(|m| m.id() == "traffic")
        .expect("the plugin lists traffic");
    assert_eq!(
        traffic.samples().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["requests_per_s", "error_pct"]
    );
    assert_eq!(traffic.interval(), Duration::from_secs(30));
    assert!(beacon_core::plugin::validate_inputs(&plugin).is_ok());
    assert!(traffic.applies_to(&host(
        Some("url = \"http://app.internal:8080/metrics\""),
        None
    )));
}

#[test]
fn prepare_checks_the_url_and_the_thresholds() {
    let traffic = TrafficMetric::new(Arc::new(Scraper::new()));
    let url = "http://app.internal:8080/metrics";
    assert!(traffic
        .prepare(&host(Some(&traffic_at(url, "")), None))
        .is_ok());
    assert!(traffic
        .prepare(&host(
            Some(&traffic_at(
                url,
                "counter = \"nginx_http_requests_total\"\nstatus_label = \"status\"\n\
                 error_degraded_pct = 1\nerror_down_pct = 100\nmin_requests = 100000\n\
                 interval = \"1m\""
            )),
            None
        ))
        .is_ok());

    // The URL, as the exporter's is checked, naming traffic's.
    for (raw, expected) in [
        (
            "app.internal:8080/metrics",
            "traffic url must start with http:// or https://",
        ),
        (
            "http://admin:hunter2@app.internal:8080/metrics",
            "traffic url must not carry a username or password",
        ),
    ] {
        let err = traffic
            .prepare(&host(Some(&traffic_at(raw, "")), None))
            .expect_err(raw);
        assert_eq!(err.0, expected, "{raw}");
        assert!(!err.0.contains("hunter2"));
    }

    for (extra, key) in [
        ("error_degraded_pct = 0", "error_degraded_pct"),
        ("error_degraded_pct = 101", "error_degraded_pct"),
        ("error_down_pct = 0", "error_down_pct"),
        ("error_down_pct = 101", "error_down_pct"),
        ("min_requests = 0", "min_requests"),
        ("min_requests = 100001", "min_requests"),
        ("counter = \"\"", "counter"),
        ("status_label = \"\"", "status_label"),
        ("countr = \"x\"", "countr"),
        ("interval = 30", "interval"),
    ] {
        let err = traffic
            .prepare(&host(Some(&traffic_at(url, extra)), None))
            .expect_err(extra);
        assert!(
            err.0
                .starts_with("invalid [target.settings.host.traffic]: "),
            "{extra}: {}",
            err.0
        );
        assert!(err.0.contains(key), "{extra}: {}", err.0);
    }

    // A URL target cannot carry traffic.
    let mut url_target = beacon_core::testing::sample_target();
    url_target.settings = host(Some(&traffic_at(url, "")), None).settings;
    assert!(traffic.prepare(&url_target).is_err());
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

fn rates(per_s: f64, error_pct: Option<f64>) -> Vec<(String, f64)> {
    let mut samples = vec![("requests_per_s".to_string(), per_s)];
    if let Some(pct) = error_pct {
        samples.push(("error_pct".to_string(), pct));
    }
    samples
}

#[test]
fn the_describe_lines() {
    let traffic = TrafficMetric::new(Arc::new(Scraper::new()));
    let target = host(Some("url = \"http://app.internal:8080/metrics\""), None);
    let describe = |change, reason: Option<&DownReason>, samples: &[(String, f64)]| {
        traffic.describe(&target, &facts(change, reason, samples))
    };

    let breach = DownReason::Check("12.3% of requests failed with 5xx (37 of 300)".into());
    assert_eq!(
        describe(AlertChange::Down, Some(&breach), &rates(10.0, Some(12.34))),
        Some("app: 12.3% of requests fail with 5xx".to_string())
    );
    assert_eq!(
        describe(AlertChange::Degraded, None, &rates(10.0, Some(7.0))),
        Some("app: 7.0% of requests fail with 5xx".to_string())
    );
    assert_eq!(
        describe(AlertChange::Degraded, None, &[]),
        Some("app: requests are failing with 5xx".to_string()),
        "no sample to quote"
    );

    // Down because its own URL failed, not because of 5xx.
    assert_eq!(
        describe(AlertChange::Down, Some(&DownReason::ConnectRefused), &[]),
        Some("app: the traffic metrics URL failed (connection refused)".to_string())
    );

    for change in [AlertChange::Recovered, AlertChange::Improved] {
        assert_eq!(
            describe(change, None, &rates(10.0, Some(0.5))),
            Some("app: server errors are back to normal".to_string())
        );
        assert_eq!(
            describe(change, None, &rates(10.0, None)),
            Some("app: server errors are back to normal".to_string())
        );
    }
    // Down to Degraded is a recovery, but the errors are not normal yet.
    assert_eq!(
        describe(AlertChange::Recovered, None, &rates(10.0, Some(7.0))),
        Some("app: 7.0% of requests fail with 5xx".to_string())
    );
}
