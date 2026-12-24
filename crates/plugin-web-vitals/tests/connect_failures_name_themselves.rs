//! A connection that cannot be made at all names itself in the operating
//! system's words, the same in every web-vitals probe, and never reads as a
//! timeout.
//!
//! Rationale: a host that has been unreachable for days answers "no route"
//! a few seconds into each connect. `uptime` said so, while `tls`, `perf`
//! and `headers` called the same failure "connection timed out", which sends
//! the reader after a slow server that does not exist.
//!
//! Why `224.0.0.1`: both Linux and macOS refuse a TCP connect to a multicast
//! address before any packet leaves the machine, so it is a real "could not
//! connect" with no network and no runner configuration involved. The words
//! differ by platform ("Network is unreachable" on Linux, "Address family
//! not supported by protocol family" on macOS), so only the prefix is
//! asserted, never the system's words or its errno.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::{Measurement, Metric};
use beacon_plugin_web_vitals::metrics::fetch::Fetcher;
use beacon_plugin_web_vitals::metrics::headers::HeadersMetric;
use beacon_plugin_web_vitals::metrics::perf::PerfMetric;
use beacon_plugin_web_vitals::metrics::tls::TlsMetric;
use beacon_plugin_web_vitals::metrics::uptime::UptimeMetric;

const PREFIX: &str = "could not connect: ";

fn target(url: &str) -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(60),
        timeout: Duration::from_secs(5),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(300),
        remind_every: None,
        settings: Default::default(),
        scope: Default::default(),
    }
}

/// Run one probe and assert it ended well inside the target's 5 s timeout.
async fn timed(name: &str, probe: impl Future<Output = Measurement>) -> Measurement {
    let started = Instant::now();
    let m = probe.await;
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "a TCP connect to a multicast address was not refused at once here: \
         this test's premise does not hold ({name} took {took:?})"
    );
    m
}

#[tokio::test]
async fn every_web_vitals_probe_names_a_connect_failure_in_the_same_words() {
    let t = target("https://admin:hunter2@224.0.0.1:443/");
    let uptime = UptimeMetric::default();
    uptime.prepare(&t).unwrap();
    let fetcher = Arc::new(Fetcher::default());

    let up = timed("uptime", uptime.probe(&t)).await;
    let tls = timed("tls", TlsMetric::default().probe(&t)).await;
    let perf = timed("perf", PerfMetric::new(fetcher.clone()).probe(&t)).await;
    let headers = timed("headers", HeadersMetric::new(fetcher).probe(&t)).await;

    // The positive-control half: uptime already names it.
    let u = match &up.outcome {
        Outcome::Down {
            reason: DownReason::Check(u),
        } => u.clone(),
        other => panic!("uptime: {other:?}"),
    };
    assert!(
        u.starts_with(PREFIX) && u.len() > PREFIX.len(),
        "uptime names the failure: {u}"
    );

    assert_eq!(
        tls.outcome,
        Outcome::Down {
            reason: DownReason::Check(u.clone())
        },
        "tls names the failure as uptime does"
    );
    let skipped = Outcome::Skipped {
        reason: format!("no response: {u}"),
    };
    assert_eq!(perf.outcome, skipped, "perf");
    assert_eq!(headers.outcome, skipped, "headers");

    // Neither a refusal nor a timeout, and nothing from the URL.
    for (name, m) in [
        ("uptime", &up),
        ("tls", &tls),
        ("perf", &perf),
        ("headers", &headers),
    ] {
        let text = match &m.outcome {
            Outcome::Down { reason } => reason.to_string(),
            Outcome::Skipped { reason } => reason.clone(),
            other => panic!("{name}: {other:?}"),
        };
        assert!(
            !text.contains("connection refused") && !text.contains("timed out"),
            "{name}: {text}"
        );
        assert!(
            !text.contains("hunter2") && !text.contains("admin"),
            "{name} leaks the URL's credentials: {text}"
        );
    }
}
