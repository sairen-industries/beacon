//! Every response carries the defence-in-depth headers in `SECURITY_HEADERS`:
//! API JSON, the SPA shell, bundled assets, JSON 404s and the 401 the auth
//! layer returns. A header set only on some routes protects nothing, since a
//! browser can be pointed at whichever route lacks it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response};
use beacon_core::api::test_support::test_router_with;
use beacon_core::api::SECURITY_HEADERS;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use tower::ServiceExt;

fn app() -> axum::Router {
    test_router_with(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        vec![Arc::new(StubPlugin)],
        Some("t".into()),
    )
}

async fn send(path: &str, token: Option<&str>) -> Response<Body> {
    let mut req = Request::builder().uri(path);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    app()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

fn assert_secured(res: &Response<Body>, what: &str) {
    for (name, value) in SECURITY_HEADERS {
        assert_eq!(
            res.headers().get(*name).and_then(|v| v.to_str().ok()),
            Some(*value),
            "{what} is missing {name}"
        );
    }
}

#[tokio::test]
async fn an_api_response_carries_the_headers() {
    let res = send("/api/status", Some("t")).await;
    assert_eq!(res.status(), 200);
    assert_secured(&res, "GET /api/status");
}

#[tokio::test]
async fn the_spa_shell_carries_the_headers() {
    let res = send("/", None).await;
    assert_eq!(res.status(), 200);
    assert_secured(&res, "GET /");
}

#[tokio::test]
async fn a_bundled_asset_carries_the_headers() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist/assets");
    let file = std::fs::read_dir(dir)
        .unwrap()
        .next()
        .expect("ui/dist/assets is empty")
        .unwrap()
        .file_name();
    let path = format!("/assets/{}", file.to_str().unwrap());
    let res = send(&path, None).await;
    assert_eq!(res.status(), 200);
    assert_secured(&res, &format!("GET {path}"));
}

#[tokio::test]
async fn an_api_404_carries_the_headers() {
    let res = send("/api/nope", Some("t")).await;
    assert_eq!(res.status(), 404);
    assert_secured(&res, "GET /api/nope");
}

#[tokio::test]
async fn a_401_carries_the_headers() {
    let res = send("/api/status", None).await;
    assert_eq!(res.status(), 401);
    assert_secured(&res, "GET /api/status without a token");
}

/// The 429 the back-off answers with is built by the auth layer, like the
/// 401. One router for all eleven requests: `send` builds a new router, and
/// so a new table, on every call.
#[tokio::test]
async fn a_429_carries_the_headers() {
    let app = app();
    let mut last = None;
    for i in 0..11 {
        let req = Request::builder()
            .uri("/api/status")
            .header("authorization", format!("Bearer wrong-{i}"))
            .body(Body::empty())
            .unwrap();
        last = Some(app.clone().oneshot(req).await.unwrap());
    }
    let res = last.unwrap();
    assert_eq!(res.status(), 429, "the eleventh wrong token");
    assert_secured(&res, "GET /api/status while refused");
}
