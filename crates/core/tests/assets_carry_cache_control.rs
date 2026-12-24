//! An upgrade shows the new dashboard on the next load. The page itself
//! (`index.html`, whether asked for as `/` or served as a client route's
//! fallback) is revalidated on every load, so a browser never keeps running
//! the old shell. The bundled files under `assets/` carry a content hash in
//! their name, so they are cached for a year and never revalidated: a new
//! build gives them new names, and the revalidated shell points at those.
//!
//! The header follows the file actually served, never the requested path:
//! an old hashed asset name that a new build no longer has falls back to
//! the page, and that page must not be cached as if it were immutable.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, Response};
use beacon_core::api::test_support::test_router_with;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use tower::ServiceExt;

const REVALIDATE: &str = "no-cache";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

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

fn header_of(res: &Response<Body>, name: header::HeaderName) -> Option<&str> {
    res.headers().get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn the_page_is_revalidated() {
    let res = send("/", None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        header_of(&res, header::CACHE_CONTROL),
        Some(REVALIDATE),
        "GET / must be revalidated so an upgrade shows on the next load"
    );
}

#[tokio::test]
async fn a_client_route_is_revalidated() {
    let res = send("/targets/x", None).await;
    assert_eq!(res.status(), 200);
    assert!(
        header_of(&res, header::CONTENT_TYPE).is_some_and(|v| v.starts_with("text/html")),
        "a client route serves the page: {:?}",
        header_of(&res, header::CONTENT_TYPE)
    );
    assert_eq!(
        header_of(&res, header::CACHE_CONTROL),
        Some(REVALIDATE),
        "GET /targets/x serves the page, which must be revalidated"
    );
}

#[tokio::test]
async fn hashed_assets_are_immutable() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist/assets");
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let file = entry.unwrap().file_name();
        let path = format!("/assets/{}", file.to_str().unwrap());
        let res = send(&path, None).await;
        assert_eq!(res.status(), 200, "GET {path}");
        assert_eq!(
            header_of(&res, header::CACHE_CONTROL),
            Some(IMMUTABLE),
            "GET {path} is a hashed asset and must be cached as immutable"
        );
        seen += 1;
    }
    assert!(seen > 0, "ui/dist/assets is empty");
}

#[tokio::test]
async fn a_missing_asset_serves_the_page_revalidated() {
    let res = send("/assets/index-gone0000.js", None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        header_of(&res, header::CACHE_CONTROL),
        Some(REVALIDATE),
        "a missing asset falls back to the page, which must never be cached as immutable"
    );
}

#[tokio::test]
async fn api_404_has_no_cache_header() {
    let res = send("/api/nope", Some("t")).await;
    assert_eq!(res.status(), 404);
    assert_eq!(header_of(&res, header::CACHE_CONTROL), None);
}

#[tokio::test]
async fn ping_404_has_no_cache_header() {
    let res = send("/ping/", None).await;
    assert_eq!(res.status(), 404);
    assert_eq!(header_of(&res, header::CACHE_CONTROL), None);
}
