//! Proves a job checks in at `/ping/<token>` and `/ping/<token>/fail`
//! without the API token, and that nothing else under `/ping` counts.
//!
//! Rationale (spec §4): a cron job holds only its heartbeat token, so these
//! routes sit outside `/api`'s bearer check. A mistyped path must fail the
//! job's `curl -f` rather than read as a check-in, and an unknown token must
//! look the same on both routes for every method they accept, so a probe
//! learns nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::ping::fail_reason;
use beacon_core::api::test_support::test_router_with_tokens;
use beacon_core::domain::{Address, HeartbeatToken};
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore};
use http_body_util::BodyExt;
use tower::ServiceExt;

const TOKEN: &str = "nightlyBackupJobToken_0123";
const UNKNOWN: &str = "someOtherTokenOfTheRightShape";

fn token() -> HeartbeatToken {
    HeartbeatToken::parse(TOKEN).unwrap()
}

fn app(store: &Arc<FakeStore>) -> axum::Router {
    let mut target = sample_target();
    target.address = Address::Heartbeat { token: token() };
    test_router_with_tokens(
        Arc::clone(store) as Arc<dyn Store>,
        vec![target],
        vec![],
        Some("api-secret".into()),
        None,
    )
}

struct Reply {
    status: StatusCode,
    content_type: Option<String>,
    body: Vec<u8>,
}

async fn send(app: &axum::Router, method: &str, path: &str, body: Vec<u8>) -> Reply {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        status,
        content_type,
        body,
    }
}

async fn row(store: &FakeStore) -> Option<beacon_core::store::CheckInRow> {
    store.checkin(&token().hash()).await.unwrap()
}

#[tokio::test]
async fn a_checkin_needs_no_bearer_and_is_recorded() {
    let store = Arc::new(FakeStore::new());
    let reply = send(&app(&store), "GET", &format!("/ping/{TOKEN}"), vec![]).await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, b"OK\n");
    assert_eq!(
        reply.content_type.as_deref(),
        Some("text/plain; charset=utf-8")
    );
    let row = row(&store).await.expect("the check-in is recorded");
    assert!(row.last_ok.is_some(), "{row:?}");
    assert_eq!(row.last_fail, None);
}

#[tokio::test]
async fn post_and_head_check_in_too() {
    let store = Arc::new(FakeStore::new());
    let app = app(&store);

    let post = send(&app, "POST", &format!("/ping/{TOKEN}"), b"ignored".to_vec()).await;
    assert_eq!(post.status, StatusCode::OK);
    assert_eq!(post.body, b"OK\n");
    let after_post = row(&store).await.expect("POST records a check-in");
    assert!(after_post.last_ok.is_some());

    let head_store = Arc::new(FakeStore::new());
    let head = send(
        &self::app(&head_store),
        "HEAD",
        &format!("/ping/{TOKEN}"),
        vec![],
    )
    .await;
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.body.is_empty(), "HEAD has no body: {:?}", head.body);
    let after_head = row(&head_store).await.expect("HEAD records a check-in");
    assert!(after_head.last_ok.is_some());
}

#[tokio::test]
async fn an_unknown_token_is_an_empty_404_everywhere() {
    let store = Arc::new(FakeStore::new());
    let app = app(&store);

    for token in [UNKNOWN, "x"] {
        for path in [format!("/ping/{token}"), format!("/ping/{token}/fail")] {
            for method in ["GET", "POST", "HEAD"] {
                let reply = send(&app, method, &path, b"reason".to_vec()).await;
                assert_eq!(reply.status, StatusCode::NOT_FOUND, "{method} {path}");
                assert!(reply.body.is_empty(), "{method} {path}: {:?}", reply.body);
            }
        }
    }
    assert_eq!(store.checkin_rows(), 0, "nothing is recorded");
}

#[tokio::test]
async fn a_mistyped_ping_path_is_404_never_the_gui() {
    let store = Arc::new(FakeStore::new());
    let app = app(&store);

    for path in [
        format!("/ping/{TOKEN}/start"),
        format!("/ping/{TOKEN}/fail/x"),
        "/ping".to_string(),
        "/ping/".to_string(),
    ] {
        for method in ["GET", "POST"] {
            let reply = send(&app, method, &path, vec![]).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{method} {path}");
            assert!(reply.body.is_empty(), "{method} {path}: {:?}", reply.body);
            assert!(
                !reply
                    .content_type
                    .as_deref()
                    .is_some_and(|ct| ct.contains("text/html")),
                "{method} {path} served the GUI"
            );
        }
    }
    assert_eq!(store.checkin_rows(), 0, "nothing is recorded");
}

#[tokio::test]
async fn a_query_and_trailing_slash_are_accepted() {
    for path in [
        format!("/ping/{TOKEN}?rid=42"),
        format!("/ping/{TOKEN}/"),
        format!("/ping/{TOKEN}/fail/"),
        format!("/ping/{TOKEN}/fail?rid=42"),
    ] {
        let store = Arc::new(FakeStore::new());
        let reply = send(&app(&store), "GET", &path, vec![]).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        assert_eq!(reply.body, b"OK\n", "{path}");
        let row = row(&store).await;
        assert!(row.is_some(), "{path} is recorded");
    }
}

#[tokio::test]
async fn fail_records_the_body_as_the_reason() {
    let store = Arc::new(FakeStore::new());
    let app = app(&store);

    let reply = send(
        &app,
        "POST",
        &format!("/ping/{TOKEN}/fail"),
        b"  disk full on /backup  ".to_vec(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, b"OK\n");
    let row = row(&store).await.expect("the fail is recorded");
    assert!(row.last_fail.is_some(), "{row:?}");
    assert_eq!(row.last_ok, None);
    assert_eq!(row.fail_reason.as_deref(), Some("disk full on /backup"));

    // A GET carries no body, so no reason, and it clears the old one.
    let reply = send(&app, "GET", &format!("/ping/{TOKEN}/fail"), vec![]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let row = self::row(&store).await.expect("the fail is recorded");
    assert_eq!(row.fail_reason, None);
}

#[test]
fn a_fail_reason_is_one_line_of_plain_text() {
    assert_eq!(
        fail_reason(b"disk\nfull\r\n\t\x1b[31mred").as_deref(),
        Some("disk full [31mred")
    );
    assert_eq!(fail_reason(b""), None);
    assert_eq!(fail_reason(b" \r\n\t  "), None);

    let long = "é".repeat(2000);
    let cut = fail_reason(long.as_bytes()).expect("a reason");
    assert!(cut.len() <= 1024, "{} bytes", cut.len());
    assert!(
        cut.len() >= 1022,
        "cut no shorter than it must be: {}",
        cut.len()
    );
    assert!(cut.chars().all(|c| c == 'é'), "cut on a char boundary");

    assert_eq!(
        fail_reason(b"bad \xff byte").as_deref(),
        Some("bad \u{fffd} byte")
    );
}

#[tokio::test]
async fn an_oversized_body_is_413() {
    let store = Arc::new(FakeStore::new());
    let reply = send(
        &app(&store),
        "POST",
        &format!("/ping/{TOKEN}/fail"),
        vec![b'a'; 11 * 1024],
    )
    .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(store.checkin_rows(), 0, "nothing is recorded");
}

#[tokio::test]
async fn a_store_failure_is_503() {
    let store = Arc::new(FakeStore::new());
    store.fail_record_checkin();
    let app = app(&store);

    for path in [format!("/ping/{TOKEN}"), format!("/ping/{TOKEN}/fail")] {
        let reply = send(&app, "GET", &path, vec![]).await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(reply.body, b"store unavailable\n", "{path}");
    }
}

#[tokio::test]
async fn the_api_still_needs_its_token() {
    let store = Arc::new(FakeStore::new());
    let reply = send(&app(&store), "GET", "/api/status", vec![]).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}
