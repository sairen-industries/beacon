//! Wrong tokens are backed off per client address, on `/api` and `/metrics`.
//!
//! Rationale (row 7.7): nothing slowed someone guessing the API token or the
//! metrics token. After ten different wrong tokens from one address inside a
//! minute, every token from that address is refused with 429 and
//! `Retry-After` for a minute, the correct one included, or the guesser
//! would lose nothing. What must not be caught by it is pinned here too: a
//! request with no token, a stale token repeated by a dashboard, another
//! address, the public health and readiness paths, and a job's check-in at
//! `/ping`, where a refusal would be a false Down.
//!
//! Each request names the address it comes "from" by carrying the
//! `ConnectInfo` the daemon's listener would attach. The table's clock is
//! the test's, so no test sleeps through a window.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use beacon_core::api::backoff::Backoff;
use beacon_core::api::test_support::test_router_with_backoff;
use beacon_core::domain::{Address, HeartbeatToken, TargetId};
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use http_body_util::BodyExt;
use tower::ServiceExt;

const API: &str = "Bearer api-secret";
const SCRAPE: &str = "Bearer scrape-secret";
const HEARTBEAT: &str = "nightlyBackupJobToken_0123";

const A: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
const B: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));

/// A router over a back-off table whose clock the test moves.
struct Site {
    app: axum::Router,
    store: Arc<FakeStore>,
    secs: Arc<AtomicU64>,
}

impl Site {
    /// With the API token `api-secret` and the metrics token `scrape-secret`.
    fn new() -> Self {
        Self::with_tokens(Some("api-secret"), Some("scrape-secret"))
    }

    fn with_tokens(token: Option<&str>, metrics_token: Option<&str>) -> Self {
        let store = Arc::new(FakeStore::new());
        let secs = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let clock_secs = Arc::clone(&secs);
        let backoff = Arc::new(Backoff::with_clock(Arc::new(move || {
            start + Duration::from_secs(clock_secs.load(Ordering::SeqCst))
        })));

        let mut job = sample_target();
        job.id = TargetId("job".into());
        job.name = "job".into();
        job.address = Address::Heartbeat {
            token: HeartbeatToken::parse(HEARTBEAT).unwrap(),
        };

        let app = test_router_with_backoff(
            Arc::clone(&store) as Arc<dyn Store>,
            vec![sample_target(), job],
            vec![Arc::new(StubPlugin)],
            token.map(str::to_owned),
            metrics_token.map(str::to_owned),
            backoff,
        );
        Self { app, store, secs }
    }

    fn advance(&self, secs: u64) {
        self.secs.fetch_add(secs, Ordering::SeqCst);
    }

    /// `GET path` from `from` (no peer address when `None`), with
    /// `authorization` as the raw header value, if any.
    async fn get(&self, from: Option<IpAddr>, path: &str, authorization: Option<&str>) -> Reply {
        let mut req = Request::builder().uri(path);
        if let Some(value) = authorization {
            req = req.header("authorization", value);
        }
        let mut req = req.body(Body::empty()).unwrap();
        if let Some(ip) = from {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(ip, 40000)));
        }
        let res = self.app.clone().oneshot(req).await.unwrap();
        let header = |name: &str| {
            res.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let status = res.status();
        let retry_after = header("retry-after");
        let content_type = header("content-type");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            retry_after,
            content_type,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// The status of `GET path`.
    async fn status(
        &self,
        from: Option<IpAddr>,
        path: &str,
        authorization: Option<&str>,
    ) -> StatusCode {
        self.get(from, path, authorization).await.status
    }

    /// Present `n` distinct wrong tokens on `path`, numbered from `first`.
    /// Each must be answered 401.
    async fn wrong(&self, from: Option<IpAddr>, path: &str, first: usize, n: usize) {
        for i in first..first + n {
            let status = self
                .status(from, path, Some(&format!("Bearer wrong-{i}")))
                .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "wrong token number {i} on {path}"
            );
        }
    }

    /// Ten wrong tokens from `from`, then proof that it is refused: the
    /// correct token is 429.
    async fn refuse(&self, from: Option<IpAddr>) {
        self.wrong(from, "/api/status", 0, 10).await;
        assert_eq!(
            self.status(from, "/api/status", Some(API)).await,
            StatusCode::TOO_MANY_REQUESTS,
            "after ten wrong tokens the address is refused"
        );
    }
}

struct Reply {
    status: StatusCode,
    retry_after: Option<String>,
    content_type: Option<String>,
    body: String,
}

#[tokio::test]
async fn ten_wrong_tokens_are_each_401_and_then_tokens_are_refused() {
    let site = Site::new();
    site.wrong(A, "/api/status", 0, 10).await;

    let reply = site.get(A, "/api/status", Some("Bearer wrong-10")).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply.retry_after.as_deref(), Some("60"));
    assert_eq!(
        reply.content_type.as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        reply.body,
        "too many wrong tokens from this address; retry in 60 seconds"
    );
}

#[tokio::test]
async fn while_refused_the_correct_token_is_refused_too() {
    let site = Site::new();
    site.wrong(A, "/api/status", 0, 10).await;
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn the_refusal_ends_after_a_minute() {
    let site = Site::new();
    site.wrong(A, "/api/status", 0, 10).await;

    site.advance(59);
    let reply = site.get(A, "/api/status", Some(API)).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply.retry_after.as_deref(), Some("1"));

    site.advance(1);
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK
    );
}

/// Review Focus 2: a dashboard keeps polling during a refusal. If refused
/// requests counted, the refusal would never end while a tab was open.
#[tokio::test]
async fn refused_requests_do_not_extend_the_refusal() {
    let site = Site::new();
    site.wrong(A, "/api/status", 0, 10).await;

    for i in 0..100 {
        if i % 2 == 0 {
            site.advance(1);
        }
        let authorization = if i % 2 == 0 {
            API.to_owned()
        } else {
            format!("Bearer another-wrong-{i}")
        };
        assert_eq!(
            site.status(A, "/api/status", Some(&authorization)).await,
            StatusCode::TOO_MANY_REQUESTS,
            "request {i} during the refusal"
        );
    }
    // The loop moved the clock 50 s. Ten more make the minute.
    site.advance(10);
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK,
        "60 s after the tenth wrong token"
    );
}

/// Review Focus 1: a dashboard holding one stale token sends several
/// requests per page load. They are one wrong token, not several.
#[tokio::test]
async fn the_same_wrong_token_repeated_counts_once() {
    let site = Site::new();
    for i in 0..50 {
        assert_eq!(
            site.status(A, "/api/status", Some("Bearer stale")).await,
            StatusCode::UNAUTHORIZED,
            "request {i} with the stale token"
        );
    }
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK
    );
}

/// No header, another scheme or an empty credential is not a guess.
#[tokio::test]
async fn a_request_with_no_token_is_never_counted() {
    let site = Site::new();
    // Nine wrong tokens first: one more counted, of any kind, would refuse.
    site.wrong(A, "/api/status", 0, 9).await;
    for i in 0..50 {
        assert_eq!(
            site.status(A, "/api/status", None).await,
            StatusCode::UNAUTHORIZED,
            "request {i} with no header"
        );
        // "c2NyYXBl" is base64 for "scrape": another scheme is not a guess.
        assert_eq!(
            site.status(A, "/api/status", Some("Basic c2NyYXBl")).await,
            StatusCode::UNAUTHORIZED,
            "request {i} with a Basic header"
        );
        assert_eq!(
            site.status(A, "/metrics", None).await,
            StatusCode::UNAUTHORIZED,
            "request {i} to /metrics with no header"
        );
    }
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_request_with_no_token_is_401_not_429_while_refused() {
    let site = Site::new();
    site.refuse(A).await;
    for path in ["/api/status", "/metrics"] {
        assert_eq!(
            site.status(A, path, None).await,
            StatusCode::UNAUTHORIZED,
            "{path} with no header"
        );
        assert_eq!(
            site.status(A, path, Some("Basic c2NyYXBl")).await,
            StatusCode::UNAUTHORIZED,
            "{path} with a Basic header"
        );
    }
}

#[tokio::test]
async fn another_address_is_not_refused() {
    let site = Site::new();
    site.refuse(A).await;
    assert_eq!(
        site.status(B, "/api/status", Some(API)).await,
        StatusCode::OK
    );
    assert_eq!(
        site.status(B, "/metrics", Some(SCRAPE)).await,
        StatusCode::OK
    );
}

/// Review Focus 3: an operator and a guesser behind one address. The
/// operator's correct token must not hand the guesser a fresh allowance.
#[tokio::test]
async fn a_correct_token_does_not_clear_the_count() {
    let site = Site::new();
    site.wrong(A, "/api/status", 0, 9).await;
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK
    );
    site.wrong(A, "/api/status", 9, 1).await;
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn metrics_and_the_api_share_one_count() {
    let site = Site::new();
    site.wrong(A, "/metrics", 0, 5).await;
    site.wrong(A, "/api/status", 5, 5).await;

    let reply = site.get(A, "/metrics", Some(SCRAPE)).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS, "/metrics");
    assert_eq!(reply.retry_after.as_deref(), Some("60"));
    assert_eq!(
        reply.body,
        "too many wrong tokens from this address; retry in 60 seconds"
    );
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::TOO_MANY_REQUESTS,
        "/api/status"
    );
}

/// Review Focus 5: the container health check asks `/api/ready` from an
/// address that may be refused. It must still be answered.
#[tokio::test]
async fn health_and_ready_answer_while_the_address_is_refused() {
    let site = Site::new();
    site.refuse(A).await;
    for authorization in [None, Some("Bearer wrong-99"), Some(API)] {
        assert_eq!(
            site.status(A, "/api/health", authorization).await,
            StatusCode::OK,
            "/api/health with {authorization:?}"
        );
        let ready = site.status(A, "/api/ready", authorization).await;
        assert!(
            ready == StatusCode::OK || ready == StatusCode::SERVICE_UNAVAILABLE,
            "/api/ready with {authorization:?} answers readiness, 200 or 503: {ready}"
        );
    }
    // A wrong token on a public path is not a guess at anything: twenty of
    // them from another address leave it free to use the API.
    for i in 0..20 {
        assert_eq!(
            site.status(B, "/api/health", Some(&format!("Bearer wrong-{i}")))
                .await,
            StatusCode::OK,
            "/api/health with wrong token {i}"
        );
    }
    assert_eq!(
        site.status(B, "/api/status", Some(API)).await,
        StatusCode::OK
    );
}

/// A refused check-in would be a missed check-in, and so a false Down for a
/// job that ran. `/ping` is outside the back-off in both directions.
#[tokio::test]
async fn ping_is_never_counted_or_refused() {
    let site = Site::new();
    site.refuse(A).await;
    let reply = site.get(A, &format!("/ping/{HEARTBEAT}"), None).await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "a check-in from a refused address"
    );
    assert_eq!(reply.body, "OK\n");
    let hash = HeartbeatToken::parse(HEARTBEAT).unwrap().hash();
    let row = site
        .store
        .checkin(&hash)
        .await
        .unwrap()
        .expect("the check-in is recorded");
    assert!(row.last_ok.is_some(), "{row:?}");

    for i in 0..50 {
        let reply = site
            .get(
                B,
                &format!("/ping/someOtherTokenOfTheRightShape{i:02}"),
                None,
            )
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "unknown heartbeat {i}");
        assert_eq!(reply.body, "");
    }
    assert_eq!(
        site.status(B, "/api/status", Some(API)).await,
        StatusCode::OK,
        "unknown heartbeat tokens are not counted against the address"
    );
}

/// Review Focus 6: with no peer address every request shares one count. It
/// is never let through uncounted.
#[tokio::test]
async fn requests_with_no_peer_address_share_one_count() {
    let site = Site::new();
    site.wrong(None, "/api/status", 0, 10).await;
    assert_eq!(
        site.status(None, "/api/status", Some(API)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // An address that did arrive is counted apart from the shared key.
    assert_eq!(
        site.status(A, "/api/status", Some(API)).await,
        StatusCode::OK
    );
}

/// Control: with no token configured the server is loopback only, and
/// nothing is checked, counted or refused.
#[tokio::test]
async fn without_a_configured_token_nothing_is_counted() {
    let site = Site::with_tokens(None, None);
    for i in 0..20 {
        for path in ["/api/status", "/metrics"] {
            assert_eq!(
                site.status(A, path, Some(&format!("Bearer anything-{i}")))
                    .await,
                StatusCode::OK,
                "request {i} to {path}"
            );
        }
    }
}
