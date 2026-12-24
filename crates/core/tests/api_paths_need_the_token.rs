//! Without the token, nothing under `/api` can be read, not even which
//! paths exist.
//!
//! Rationale (rows 1.7 and 7.7): the token gate had two gaps. An empty
//! `BEACON_API_TOKEN` matched a request with no `Authorization` header, so it
//! admitted everyone. And a path that matched no route answered 404 without
//! any token check, while a real route answered 401, so anyone could map the
//! API. The paths that answer without the token are listed here by hand, so
//! making another one public is a decision someone has to write down.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::test_support::test_router_with_tokens;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn app(token: Option<&str>) -> axum::Router {
    test_router_with_tokens(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        vec![Arc::new(StubPlugin)],
        token.map(str::to_owned),
        None,
    )
}

/// Send `method path` with `authorization` as the raw header value, if any.
async fn send(
    app: &axum::Router,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(value) = authorization {
        req = req.header("authorization", value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// `BEACON_API_TOKEN=` (a compose `${BEACON_API_TOKEN}` left unset) reaches
/// the server as `Some("")`. A request with no header presents "" too, so an
/// empty token must match nothing, or it opens the whole API to anyone.
#[tokio::test]
async fn an_empty_api_token_unlocks_nothing() {
    let app = app(Some(""));
    let (status, _) = send(&app, "GET", "/api/status", None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "GET /api/status with no Authorization header, under an empty API token"
    );
    let (status, _) = send(&app, "GET", "/api/status", Some("Bearer ")).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "GET /api/status with an empty Bearer credential, under an empty API token"
    );
}

/// The `/api` paths that answer without the token. Written out here, not
/// taken from the crate, so making a path public means editing this list.
const PUBLIC: &[&str] = &["/api/health", "/api/ready"];

/// Review Focus 7: a path that matches no route, or only looks like a public
/// one, tells a caller without the token nothing: the same 401 a real route
/// gives.
#[tokio::test]
async fn an_unmatched_api_path_without_the_token_is_401() {
    let app = app(Some("t"));
    for method in ["GET", "POST", "DELETE"] {
        for path in [
            "/api",
            "/api/",
            "/api/nope",
            "/api/status/",
            "/api/targets/x/nope",
            "/api/targets/a/b/c/d",
            "/api/health/x",
            "/api/ready/",
            "/api/readyz",
        ] {
            let (status, _) = send(&app, method, path, None).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {path} without a token"
            );
        }
    }
}

#[tokio::test]
async fn a_wrong_token_on_an_unmatched_path_is_401() {
    let (status, _) = send(&app(Some("t")), "GET", "/api/nope", Some("Bearer wrong")).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "GET /api/nope with a wrong token"
    );
}

#[tokio::test]
async fn the_public_api_paths_are_exactly_these() {
    assert_eq!(
        PUBLIC,
        beacon_core::api::PUBLIC_API_PATHS,
        "a path was made public, or stopped being public, without this list being edited"
    );
    let app = app(Some("t"));
    let (status, _) = send(&app, "GET", "/api/health", None).await;
    assert_eq!(status, StatusCode::OK, "GET /api/health without a token");
    let (status, _) = send(&app, "GET", "/api/ready", None).await;
    assert!(
        status == StatusCode::OK || status == StatusCode::SERVICE_UNAVAILABLE,
        "GET /api/ready without a token answers readiness, 200 or 503, never 401: {status}"
    );
}

/// Every route registered in `api/mod.rs`, read from its source, so a route
/// added later is covered without editing this test: one registered outside
/// the token layer answers without the token and fails here.
#[tokio::test]
async fn every_registered_api_route_needs_the_token_unless_listed() {
    let source = include_str!("../src/api/mod.rs");
    let source = source
        .split("pub mod test_support")
        .next()
        .expect("split yields a first piece");
    let mut paths: Vec<String> = source
        .split('"')
        .filter(|quoted| quoted.starts_with("/api"))
        .filter(|path| !path.contains("{*"))
        .map(|path| {
            path.split('/')
                .map(|segment| {
                    if segment.starts_with('{') && segment.ends_with('}') {
                        "x"
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    paths.sort();
    paths.dedup();

    // The scan must not pass by finding nothing.
    assert!(
        paths.iter().any(|p| p == "/api/status"),
        "the scan lost /api/status: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p == "/api/targets/x/history"),
        "the scan lost /api/targets/{{id}}/history: {paths:?}"
    );
    assert!(paths.len() >= 20, "only {} paths: {paths:?}", paths.len());

    let app = app(Some("t"));
    for path in &paths {
        let (status, _) = send(&app, "GET", path, None).await;
        if PUBLIC.contains(&path.as_str()) {
            assert_ne!(
                status,
                StatusCode::UNAUTHORIZED,
                "GET {path} is public and must answer without a token"
            );
        } else {
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "GET {path} without a token"
            );
        }
    }
}

#[tokio::test]
async fn with_the_token_an_unmatched_path_is_still_a_json_404() {
    let (status, body) = send(&app(Some("t")), "GET", "/api/nope", Some("Bearer t")).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "GET /api/nope with the token"
    );
    assert_eq!(body, r#"{"error":"not found"}"#);
}

#[tokio::test]
async fn without_a_configured_token_an_unmatched_path_is_still_404() {
    let (status, body) = send(&app(None), "GET", "/api/nope", None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "GET /api/nope with no token configured"
    );
    assert_eq!(body, r#"{"error":"not found"}"#);
}

#[tokio::test]
async fn everything_outside_api_keeps_its_own_rule() {
    let app = app(Some("t"));
    for path in ["/", "/targets/x"] {
        let (status, body) = send(&app, "GET", path, None).await;
        assert_eq!(status, StatusCode::OK, "GET {path} is the GUI shell");
        assert!(
            body.to_lowercase().contains("<!doctype"),
            "GET {path} is the GUI shell: {body}"
        );
    }
    let (status, _) = send(&app, "GET", "/metrics", None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "GET /metrics without a token"
    );
    let (status, body) = send(&app, "GET", "/ping/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "GET /ping/nope");
    assert_eq!(body, "", "GET /ping/nope has an empty body");
}
