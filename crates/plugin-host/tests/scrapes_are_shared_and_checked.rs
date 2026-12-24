#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The scraper asks an exporter once per tick and says plainly what was
//! wrong with a reply it cannot use (spec §2).
//!
//! Every test runs against the crate's loopback `TestServer`: sharing is
//! counted in requests served, and each bad reply (a non-2xx status, HTML,
//! JSON, an oversized or sampleless body, a redirect) must come back as a
//! `BadResponse` naming it, while an endpoint that never answers is a
//! `NoResponse` with the transport `DownReason`.

use std::time::Duration;

use beacon_core::domain::{redacted_url, DownReason, TargetId};
use beacon_plugin_host::scrape::{ScrapeFailure, Scraper, MAX_BODY};
use beacon_plugin_host::test_server::{html, prom, response, status, TestServer};

const TIMEOUT: Duration = Duration::from_secs(5);
const LONG: Duration = Duration::from_secs(60);

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn target(name: &str) -> TargetId {
    TargetId(name.into())
}

async fn linux_server() -> TestServer {
    let body = fixture("node_linux.prom");
    TestServer::start(move |_| prom(&body)).await
}

#[tokio::test]
async fn a_good_reply_is_parsed_with_its_time() {
    let server = linux_server().await;
    let scraper = Scraper::new();
    let before = chrono::Utc::now();
    let scrape = scraper
        .scrape_fresh(&target("db"), &server.url("/metrics"), TIMEOUT)
        .await
        .expect("a good reply scrapes");
    let after = chrono::Utc::now();

    assert_eq!(scrape.families.get("node_cpu_seconds_total").len(), 16);
    assert!(scrape.families.has("node_memory_MemAvailable_bytes"));
    assert_eq!(scrape.families.skipped, 0);
    assert!(scrape.took > Duration::ZERO, "took {:?}", scrape.took);
    assert!(
        before <= scrape.at && scrape.at <= after,
        "at {} outside {before}..{after}",
        scrape.at
    );
}

#[tokio::test]
async fn scrape_recent_shares_a_recent_scrape() {
    let server = linux_server().await;
    let scraper = Scraper::new();
    let (db, url) = (target("db"), server.url("/metrics"));

    let first = scraper
        .scrape_recent(&db, &url, TIMEOUT, LONG)
        .await
        .unwrap();
    let second = scraper
        .scrape_recent(&db, &url, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 1, "a recent scrape is reused");
    assert_eq!(first.at, second.at, "the same scrape is handed out");

    let fresh = scraper.scrape_fresh(&db, &url, TIMEOUT).await.unwrap();
    assert_eq!(server.requests(), 2, "scrape_fresh always asks");
    assert!(fresh.at > first.at);

    // A zero max_age accepts nothing already done.
    scraper
        .scrape_recent(&db, &url, TIMEOUT, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn concurrent_callers_share_one_scrape() {
    let body = fixture("node_linux.prom");
    let server = TestServer::start(move |_| {
        std::thread::sleep(Duration::from_millis(200));
        prom(&body)
    })
    .await;
    let scraper = Scraper::new();
    let (db, url) = (target("db"), server.url("/metrics"));

    let (a, b) = tokio::join!(
        scraper.scrape_fresh(&db, &url, TIMEOUT),
        scraper.scrape_fresh(&db, &url, TIMEOUT),
    );
    assert_eq!(
        server.requests(),
        1,
        "the second caller shared the first's scrape"
    );
    assert_eq!(a.unwrap().at, b.unwrap().at);
}

#[tokio::test]
async fn slots_are_per_url() {
    let server = linux_server().await;
    let scraper = Scraper::new();
    let db = target("db");
    let (node, app) = (server.url("/metrics"), server.url("/app/metrics"));

    scraper
        .scrape_recent(&db, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    scraper
        .scrape_recent(&db, &app, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 2, "each URL is scraped");

    scraper
        .scrape_recent(&db, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    scraper
        .scrape_recent(&db, &app, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 2, "each URL's scrape is reused");
}

#[tokio::test]
async fn a_503_is_a_bad_response_naming_it() {
    let server = TestServer::start(|_| status(503)).await;
    let scraper = Scraper::new();
    let failure = scraper
        .scrape_fresh(&target("db"), &server.url("/metrics"), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse("the exporter answered 503".into())
    );
}

#[tokio::test]
async fn a_failure_is_shared_like_a_success() {
    let server = TestServer::start(|_| status(503)).await;
    let scraper = Scraper::new();
    let (db, url) = (target("db"), server.url("/metrics"));
    scraper
        .scrape_recent(&db, &url, TIMEOUT, LONG)
        .await
        .unwrap_err();
    let again = scraper
        .scrape_recent(&db, &url, TIMEOUT, LONG)
        .await
        .unwrap_err();
    assert_eq!(
        again,
        ScrapeFailure::BadResponse("the exporter answered 503".into())
    );
    assert_eq!(server.requests(), 1, "a dead exporter is asked once");
}

#[tokio::test]
async fn html_at_the_root_hints_at_metrics() {
    // node_exporter answers `/` with a landing page linking to /metrics.
    let server =
        TestServer::start(|_| html("<html><body><a href=\"/metrics\">Metrics</a></body></html>"))
            .await;
    let scraper = Scraper::new();

    // Typed the way people type it: no path at all.
    let root: url::Url = format!("http://127.0.0.1:{}", server.url("/").port().unwrap())
        .parse()
        .unwrap();
    let failure = scraper
        .scrape_fresh(&target("db"), &root, TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse(format!(
            "the reply is not Prometheus text (content-type text/html; charset=utf-8); \
             did you mean {}metrics?",
            redacted_url(&root)
        ))
    );

    // HTML anywhere else gets no guess.
    let failure = scraper
        .scrape_fresh(&target("db"), &server.url("/status"), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse(
            "the reply is not Prometheus text (content-type text/html; charset=utf-8)".into()
        )
    );
}

#[tokio::test]
async fn the_hint_never_shows_credentials() {
    let server = TestServer::start(|_| html("<html></html>")).await;
    let scraper = Scraper::new();
    let mut url = server.url("/");
    url.set_username("admin").unwrap();
    url.set_password(Some("hunter2")).unwrap();
    let failure = scraper
        .scrape_fresh(&target("db"), &url, TIMEOUT)
        .await
        .unwrap_err();
    let ScrapeFailure::BadResponse(message) = failure else {
        panic!("expected a bad response, got {failure:?}");
    };
    assert!(message.contains("did you mean"), "{message}");
    assert!(!message.contains("admin"), "{message}");
    assert!(!message.contains("hunter2"), "{message}");
}

#[tokio::test]
async fn a_json_reply_is_not_prometheus_text() {
    let server = TestServer::start(|_| {
        response(
            200,
            &["Content-Type: application/json"],
            br#"{"status":"ok"}"#,
        )
    })
    .await;
    let scraper = Scraper::new();
    let failure = scraper
        .scrape_fresh(&target("db"), &server.url("/"), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse(
            "the reply is not Prometheus text (content-type application/json)".into()
        )
    );
}

#[tokio::test]
async fn a_reply_over_8_mib_is_refused() {
    // Valid Prometheus text throughout, and no Content-Length, so only the
    // cap on bytes read can refuse it.
    let line = "big_family{shard=\"a\"} 1\n";
    let mut body = String::with_capacity(9 * 1024 * 1024 + line.len());
    while body.len() < 9 * 1024 * 1024 {
        body.push_str(line);
    }
    assert!(body.len() > MAX_BODY);
    let reply = {
        let mut r = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nConnection: close\r\n\r\n"
            .to_vec();
        r.extend_from_slice(body.as_bytes());
        r
    };
    let server = TestServer::start(move |_| reply.clone()).await;
    let scraper = Scraper::new();
    let failure = scraper
        .scrape_fresh(&target("db"), &server.url("/metrics"), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse("the reply is larger than 8 MiB".into())
    );
}

#[tokio::test]
async fn a_reply_of_exactly_8_mib_is_read() {
    // The cap is inclusive: a body of exactly MAX_BODY bytes is kept.
    let line = "big_family 1\n";
    let mut body = String::with_capacity(MAX_BODY);
    while body.len() + line.len() <= MAX_BODY {
        body.push_str(line);
    }
    while body.len() < MAX_BODY {
        body.push('\n');
    }
    assert_eq!(body.len(), MAX_BODY);
    let server = TestServer::start(move |_| prom(&body)).await;
    let scraper = Scraper::new();
    let scrape = scraper
        .scrape_fresh(&target("db"), &server.url("/metrics"), TIMEOUT)
        .await
        .expect("a reply at the cap is read");
    assert!(scrape.families.has("big_family"));
}

#[tokio::test]
async fn an_empty_or_sampleless_reply_is_refused() {
    let server = TestServer::start(|path| match path {
        "/empty" => prom(""),
        _ => prom("# HELP up Whether the target is up.\n# TYPE up gauge\n"),
    })
    .await;
    let scraper = Scraper::new();
    for path in ["/empty", "/comments"] {
        let failure = scraper
            .scrape_fresh(&target("db"), &server.url(path), TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(
            failure,
            ScrapeFailure::BadResponse("the reply has no Prometheus samples".into()),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_refused_port_is_no_response_connect_refused() {
    let server = linux_server().await;
    let url = server.url("/metrics");
    server.stop().await;
    let scraper = Scraper::new();
    let failure = scraper
        .scrape_fresh(&target("db"), &url, TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::NoResponse(DownReason::ConnectRefused)
    );
}

/// A loopback port that never completes a connect, as a firewalled port
/// that drops SYNs does: a listener with a backlog of one that is never
/// accepted from, filled by connects held open until the next one hangs.
struct SilentPort {
    addr: std::net::SocketAddr,
    _listener: tokio::net::TcpListener,
    _held: Vec<tokio::net::TcpStream>,
}

async fn silent_port() -> SilentPort {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    let listener = socket.listen(1).unwrap();
    let mut held = Vec::new();
    for _ in 0..64 {
        let connect = tokio::net::TcpStream::connect(addr);
        match tokio::time::timeout(Duration::from_millis(300), connect).await {
            Ok(stream) => held.push(stream.unwrap()),
            Err(_) => {
                return SilentPort {
                    addr,
                    _listener: listener,
                    _held: held,
                }
            }
        }
    }
    panic!(
        "the backlog never filled: {} connects completed",
        held.len()
    );
}

#[tokio::test]
async fn a_port_that_never_answers_a_connect_is_a_connect_timeout() {
    // BEACON never connected, so the reason must say so, not blame a slow
    // exporter; and it must say so within the target's timeout.
    let port = silent_port().await;
    let url: url::Url = format!("http://{}/metrics", port.addr).parse().unwrap();
    let timeout = Duration::from_secs(2);
    let scraper = Scraper::new();
    let started = std::time::Instant::now();
    let failure = scraper
        .scrape_fresh(&target("db"), &url, timeout)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::NoResponse(DownReason::ConnectTimeout)
    );
    assert!(
        started.elapsed() <= timeout + Duration::from_millis(500),
        "took {:?}, past the {timeout:?} timeout",
        started.elapsed()
    );
}

#[tokio::test]
async fn an_invalid_name_is_no_response_dns() {
    let scraper = Scraper::new();
    let url: url::Url = "http://nothing.invalid:9100/metrics".parse().unwrap();
    let failure = scraper
        .scrape_fresh(&target("db"), &url, TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(failure, ScrapeFailure::NoResponse(DownReason::Dns));
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let body = fixture("node_linux.prom");
    let server = TestServer::start(move |path| match path {
        "/metrics" => response(302, &["Location: /real/metrics"], b""),
        _ => prom(&body),
    })
    .await;
    let scraper = Scraper::new();
    let failure = scraper
        .scrape_fresh(&target("db"), &server.url("/metrics"), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        ScrapeFailure::BadResponse("the exporter answered 302".into())
    );
    assert_eq!(server.requests(), 1, "the redirect was not followed");
}

#[tokio::test]
async fn forget_drops_the_targets_slots() {
    let server = linux_server().await;
    let scraper = Scraper::new();
    let (db, web) = (target("db"), target("web"));
    let (node, app) = (server.url("/metrics"), server.url("/app/metrics"));

    scraper
        .scrape_recent(&db, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    scraper
        .scrape_recent(&db, &app, TIMEOUT, LONG)
        .await
        .unwrap();
    scraper
        .scrape_recent(&web, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 3);

    scraper.forget(&db);

    scraper
        .scrape_recent(&db, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    scraper
        .scrape_recent(&db, &app, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 5, "both of db's slots were dropped");
    scraper
        .scrape_recent(&web, &node, TIMEOUT, LONG)
        .await
        .unwrap();
    assert_eq!(server.requests(), 5, "web's slot was kept");
}
