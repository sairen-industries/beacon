//! Drives the real `UptimeMetric` against real local failure conditions.
//! Ported from `crates/core/tests/http_collector_classifies_failures.rs` when
//! `HttpCollector` moved to `UptimeMetric` in Task 7. These assertions are the
//! product's core promise — telling the customer WHICH layer failed — and
//! they are the only thing standing between a reqwest upgrade and silently
//! misreporting every DNS outage as a connect timeout.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::uptime::UptimeMetric;

fn target(url: &str) -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().expect("valid url")),
        interval: Duration::from_secs(30),
        timeout: Duration::from_secs(3),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(900),
        remind_every: None,
        settings: Default::default(),
        scope: Default::default(),
    }
}

#[tokio::test]
async fn refused_connection_reports_connect_refused() {
    let metric = UptimeMetric::default();
    let result = metric.probe(&target("http://127.0.0.1:65530/")).await;

    assert_eq!(
        result.outcome,
        Outcome::Down {
            reason: DownReason::ConnectRefused
        },
        "a closed port must report ConnectRefused, not a generic timeout"
    );
}

#[tokio::test]
async fn unresolvable_host_reports_dns() {
    let metric = UptimeMetric::default();
    let result = metric
        .probe(&target("http://this-host-does-not-exist.invalid/"))
        .await;

    assert_eq!(
        result.outcome,
        Outcome::Down {
            reason: DownReason::Dns
        },
        "an unresolvable host must report Dns, not a generic timeout"
    );
}

/// A listener that accepts, reads the request head, then does `then` with
/// the connection. Returns its port.
async fn listener<F>(then: F) -> u16
where
    F: Fn(tokio::net::TcpStream) + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = l.accept().await {
            let mut buf = [0u8; 1024];
            let mut seen = Vec::new();
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
            then(socket);
        }
    });
    port
}

/// A proxy whose app has died: it accepts and closes without answering.
async fn closes_without_answering() -> u16 {
    listener(drop).await
}

/// Ruling 5: a connection closed without an answer fails at once, and is
/// not a timeout.
#[tokio::test]
async fn a_connection_closed_without_an_answer_says_so() {
    let port = closes_without_answering().await;
    let started = std::time::Instant::now();

    let result = UptimeMetric::default()
        .probe(&target(&format!("http://127.0.0.1:{port}/")))
        .await;

    match &result.outcome {
        Outcome::Down {
            reason: DownReason::Check(text),
        } => assert!(text.starts_with("the request failed: "), "{text}"),
        other => panic!("expected Down(Check(\"the request failed: ...\")), got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

/// Review Focus 5: the new reasons are built from the error's sources,
/// never its own text, which embeds the URL and its password.
#[tokio::test]
async fn the_new_reasons_never_carry_the_url() {
    let port = closes_without_answering().await;

    let result = UptimeMetric::default()
        .probe(&target(&format!("http://admin:hunter2@127.0.0.1:{port}/")))
        .await;

    let Outcome::Down {
        reason: DownReason::Check(text),
    } = &result.outcome
    else {
        panic!("expected Down(Check(..)), got {:?}", result.outcome);
    };
    for leak in ["hunter2", "admin", "127.0.0.1", &port.to_string()] {
        assert!(
            !text.contains(leak),
            "{leak} leaked into the reason: {text}"
        );
    }
}

/// Positive control: an answer that never comes is still a response
/// timeout, after about the target's 3 s timeout.
#[tokio::test]
async fn an_answer_that_never_comes_is_still_a_response_timeout() {
    let held = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = held.clone();
    let port = listener(move |socket| keep.lock().unwrap().push(socket)).await;
    let started = std::time::Instant::now();

    let result = UptimeMetric::default()
        .probe(&target(&format!("http://127.0.0.1:{port}/")))
        .await;

    assert_eq!(
        result.outcome,
        Outcome::Down {
            reason: DownReason::ResponseTimeout
        }
    );
    let took = started.elapsed();
    assert!(
        (Duration::from_millis(2500)..Duration::from_secs(5)).contains(&took),
        "{took:?}"
    );
    drop(held);
}
