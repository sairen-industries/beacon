//! The measured fetch times each phase itself, caps what it reads, and tells
//! "the site gave no response" apart from BEACON's own failure.
//!
//! Rationale (row 2.1): perf must say which layer got slow, which reqwest
//! cannot, since it hides DNS, connect and TLS inside one request.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_plugin_web_vitals::metrics::fetch::{fetch, FetchFailure, BODY_CAP};
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

#[tokio::test]
async fn a_fetch_reports_status_headers_bytes_and_phase_timings() {
    let server = TestServer::start(|_| ok(&["X-Probe: yes"], "hello")).await;
    let report = fetch(&server.url("/health"), Duration::from_secs(5), 0)
        .await
        .unwrap();

    assert_eq!(report.status, 200);
    assert_eq!(report.headers.get("x-probe").unwrap(), "yes");
    assert_eq!(report.bytes, 5);
    assert_eq!(report.redirects, 0);
    assert_eq!(
        report.dns,
        Duration::ZERO,
        "an IP-literal host is not looked up"
    );
    assert!(report.tls.is_none(), "plain http has no handshake");
    assert_eq!(
        report.total,
        report.dns + report.connect + report.ttfb + report.transfer
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn a_body_over_the_cap_stops_at_the_cap() {
    let big = "x".repeat((BODY_CAP + 1024 * 1024) as usize);
    let server = TestServer::start(move |_| ok(&[], &big)).await;
    let report = fetch(&server.url("/"), Duration::from_secs(10), 0)
        .await
        .unwrap();
    assert!(
        report.bytes >= BODY_CAP && report.bytes < BODY_CAP + 64 * 1024,
        "{}",
        report.bytes
    );
}

#[tokio::test]
async fn a_refused_connection_is_no_response_not_a_beacon_fault() {
    let url: url::Url = "http://127.0.0.1:1/".parse().unwrap();
    let err = fetch(&url, Duration::from_secs(2), 0).await.unwrap_err();
    assert!(matches!(err, FetchFailure::NoResponse(_)), "{err:?}");
}

#[tokio::test]
async fn a_server_that_never_answers_times_out_as_no_response() {
    // Accepts, reads the request, never writes: the fetch must give up at
    // the timeout, not hang.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let url: url::Url = format!("http://{addr}/").parse().unwrap();
    let started = std::time::Instant::now();
    let err = fetch(&url, Duration::from_millis(300), 0)
        .await
        .unwrap_err();
    assert!(matches!(err, FetchFailure::NoResponse(_)), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "bounded by the timeout"
    );
}

#[tokio::test]
async fn the_report_keeps_the_final_body() {
    let server = TestServer::start(|_| ok(&[], "hello page")).await;
    let report = fetch(&server.url("/"), Duration::from_secs(5), 0)
        .await
        .unwrap();
    assert_eq!(report.body, "hello page");
    assert_eq!(report.bytes, 10);
}

#[tokio::test]
async fn a_redirect_keeps_only_the_final_hops_body() {
    let server = TestServer::start(|path| match path {
        "/a" => b"HTTP/1.1 301 Moved Permanently\r\nLocation: /b\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmoved".to_vec(),
        _ => ok(&[], "final"),
    })
    .await;
    let report = fetch(&server.url("/a"), Duration::from_secs(5), 1)
        .await
        .unwrap();
    assert_eq!((report.status, report.redirects), (200, 1));
    assert_eq!(report.body, "final");
    assert_eq!(report.bytes, 5);
}

#[tokio::test]
async fn the_body_stops_at_the_cap() {
    let big = "x".repeat((BODY_CAP + 1024) as usize);
    let server = TestServer::start(move |_| ok(&[], &big)).await;
    let report = fetch(&server.url("/"), Duration::from_secs(10), 0)
        .await
        .unwrap();
    assert_eq!(report.body.len() as u64, BODY_CAP);
    assert_eq!(report.bytes, BODY_CAP);
    assert!(report.body.iter().all(|&b| b == b'x'));
}
