//! `beacon --health-check` is the container `HEALTHCHECK`, so it must ask
//! readiness (`/api/ready`: the store reads and writes, and no probe task
//! has died), not liveness (`/api/health`, which is always ok while the
//! process answers). Each test serves both endpoints from an in-test server
//! on loopback, with `/api/health` always 200, and runs the real binary
//! against it: only `/api/ready`'s answer may decide the exit code.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::process::Output;
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use beacon_core::api::ready::READY_BUDGET;
use serde_json::{json, Value};

/// Serve `/api/health` as `200 {"status":"ok"}` and `/api/ready` as the
/// given status and body on `127.0.0.1:0`, and return the bound address.
async fn serve(ready_status: StatusCode, ready_body: Value) -> SocketAddr {
    serve_after(Duration::ZERO, ready_status, ready_body).await
}

/// As `serve`, but `/api/ready` answers only after `delay`, as the daemon
/// does when a check uses up its `READY_BUDGET`.
async fn serve_after(delay: Duration, ready_status: StatusCode, ready_body: Value) -> SocketAddr {
    let app = Router::new()
        .route(
            "/api/health",
            get(|| async { Json(json!({"status": "ok"})) }),
        )
        .route(
            "/api/ready",
            get(move || {
                let body = ready_body.clone();
                async move {
                    tokio::time::sleep(delay).await;
                    (ready_status, Json(body))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Run `beacon --health-check` against `addr` off the runtime thread, so
/// the in-test server keeps answering while the binary waits on it.
async fn health_check(addr: SocketAddr) -> Output {
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_beacon"))
            .env_clear()
            .args(["--health-check", "--listen", &addr.to_string()])
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_not_ready_daemon_fails_the_health_check() {
    let addr = serve(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"status":"not_ready","store":"write failed","tasks":{"running":1,"stopped":0}}),
    )
    .await;

    let out = health_check(addr).await;

    assert!(
        !out.status.success(),
        "a 503 from /api/ready must fail the health check"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("write failed"),
        "stderr must carry the readiness body: {stderr}"
    );
}

/// Positive control: a ready daemon passes, so the test above fails for
/// the 503 and not because the check can never pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ready_daemon_passes_the_health_check() {
    let addr = serve(
        StatusCode::OK,
        json!({"status":"ready","store":"ok","tasks":{"running":1,"stopped":0}}),
    )
    .await;

    let out = health_check(addr).await;

    assert!(
        out.status.success(),
        "a 200 from /api/ready must pass the health check; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Just past the server's own budget: the latest a daemon whose check
/// timed out, or whose supervisor stayed busy through a reload, answers.
fn just_past_the_budget() -> Duration {
    READY_BUDGET + Duration::from_millis(100)
}

/// A slow reload leaves the task counts unknown but the daemon ready. Its
/// 200 arrives only once the supervisor check has used up `READY_BUDGET`,
/// and the health check must still be waiting for it rather than flapping
/// the container unhealthy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ready_answer_that_uses_the_budget_passes_the_health_check() {
    let addr = serve_after(
        just_past_the_budget(),
        StatusCode::OK,
        json!({"status":"ready","store":"ok","tasks":null}),
    )
    .await;

    let out = health_check(addr).await;

    assert!(
        out.status.success(),
        "a 200 from /api/ready after the server's budget must pass the health check; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A stuck store answers 503 "timed out" once `READY_BUDGET` is spent. The
/// health check must wait for that answer so the body reaches docker's
/// health log, not a transport error of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_store_reaches_the_health_log() {
    let addr = serve_after(
        just_past_the_budget(),
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"status":"not_ready","store":"timed out","tasks":{"running":1,"stopped":0}}),
    )
    .await;

    let out = health_check(addr).await;

    assert!(
        !out.status.success(),
        "a 503 from /api/ready must fail the health check"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("503") && stderr.contains("timed out"),
        "stderr must carry the status and the readiness body: {stderr}"
    );
}
