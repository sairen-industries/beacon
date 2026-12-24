//! Proves `/metrics` accepts a metrics token that unlocks nothing else.
//!
//! Rationale (row 7.4): a scraper such as Prometheus stores its credential in
//! its own config, often readable by more people than BEACON's. A token that
//! reads `/metrics` only means a leaked scrape config cannot edit targets or
//! read the API. The API token still reads `/metrics`, and an `Authorization`
//! header of any other scheme is a plain 401, never a 200 or a 500.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::test_support::test_router_with_tokens;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use tower::ServiceExt;

fn app(token: Option<&str>, metrics_token: Option<&str>) -> axum::Router {
    test_router_with_tokens(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        vec![Arc::new(StubPlugin)],
        token.map(str::to_owned),
        metrics_token.map(str::to_owned),
    )
}

/// Send `GET path` with `authorization` as the raw header value, if any.
async fn send(app: &axum::Router, path: &str, authorization: Option<&str>) -> StatusCode {
    let mut req = Request::builder().uri(path);
    if let Some(value) = authorization {
        req = req.header("authorization", value);
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

fn both() -> axum::Router {
    app(Some("api"), Some("scrape"))
}

#[tokio::test]
async fn the_metrics_token_reads_metrics() {
    assert_eq!(
        send(&both(), "/metrics", Some("Bearer scrape")).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_metrics_token_reads_nothing_else() {
    assert_eq!(
        send(&both(), "/api/status", Some("Bearer scrape")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_api_token_still_reads_metrics() {
    assert_eq!(
        send(&both(), "/metrics", Some("Bearer api")).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_wrong_token_is_refused() {
    assert_eq!(
        send(&both(), "/metrics", Some("Bearer nope")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_non_bearer_header_is_refused() {
    // "c2NyYXBl" is base64 for "scrape": a scraper set up for basic auth
    // with the right secret still presents the wrong scheme.
    assert_eq!(
        send(&both(), "/metrics", Some("Basic c2NyYXBl")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn without_a_metrics_token_the_api_token_is_needed() {
    let app = app(Some("api"), None);
    assert_eq!(send(&app, "/metrics", None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app, "/metrics", Some("Bearer api")).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn with_no_tokens_metrics_are_open() {
    assert_eq!(
        send(&app(None, None), "/metrics", None).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_metrics_token_alone_guards_metrics() {
    let app = app(None, Some("scrape"));
    assert_eq!(send(&app, "/metrics", None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app, "/metrics", Some("Bearer scrape")).await,
        StatusCode::OK
    );
}

/// `BEACON_METRICS_TOKEN=` (a compose `${METRICS_TOKEN}` left unset) reaches
/// the server as `Some("")`. A request with no header presents "" too, so an
/// empty token must count as no token, or it opens `/metrics` to anyone.
#[tokio::test]
async fn an_empty_metrics_token_unlocks_nothing() {
    let app = app(Some("api"), Some(""));
    assert_eq!(send(&app, "/metrics", None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app, "/metrics", Some("Bearer ")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, "/metrics", Some("Bearer api")).await,
        StatusCode::OK
    );
}

/// `BEACON_API_TOKEN=` reaches the server as `Some("")` in the same way. An
/// empty API token must not open `/metrics` to a request with no header.
#[tokio::test]
async fn an_empty_api_token_does_not_open_metrics() {
    let app = app(Some(""), None);
    assert_eq!(send(&app, "/metrics", None).await, StatusCode::UNAUTHORIZED);
}
