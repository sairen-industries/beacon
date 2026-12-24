//! Readiness: can BEACON still do its job, not only is the process up.
//!
//! Rationale (row 7.5): `/api/health` stays 200 while the store cannot
//! write or a probe task has died and its target is silently unmonitored.
//! `check` proves a store write and counts dead probe tasks, each under a
//! budget shorter than the container `HEALTHCHECK`'s timeout, so a stuck
//! store reports "timed out" instead of hanging the check. It also counts
//! configured targets that are not running because their metrics could
//! not be built (`Supervisor::not_running`): such a target is as
//! unmonitored as one whose task died, so it fails readiness the same way.
//! `/api/ready` and the `beacon_ready` gauge both call `check`, so they
//! cannot disagree.
//!
//! The endpoint is unauthenticated, like `/api/health`, so its body holds
//! only fixed strings and counts. Error text goes to the log.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use chrono::Utc;
use tokio::time::timeout;

use super::AppState;
use crate::store::PingError;
use crate::supervisor::TaskCounts;

/// How long each readiness check may take. Under the container
/// HEALTHCHECK's 3 s timeout, so a stuck store reports "timed out" instead
/// of hanging the check.
pub const READY_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// What `/api/ready` reports. Fixed strings and counts only: the endpoint
/// is unauthenticated.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Readiness {
    /// "ready" or "not_ready".
    pub status: &'static str,
    /// "ok", "read failed", "write failed" or "timed out".
    pub store: &'static str,
    /// `None` when the supervisor stayed busy past the budget.
    pub tasks: Option<TaskCounts>,
    /// Configured targets nothing probes because their metrics could not
    /// be built. A count only: this endpoint needs no token.
    pub targets_not_running: usize,
}

impl Readiness {
    /// Whether every check passed.
    pub fn is_ready(&self) -> bool {
        self.status == "ready"
    }
}

/// Run the store and task checks concurrently, each under `READY_BUDGET`,
/// then count the configured targets that are not running.
///
/// A supervisor busy past the budget (a reload holding its lock) leaves the
/// task counts unknown without failing readiness: a reload in progress is
/// not a fault.
pub async fn check(state: &AppState) -> Readiness {
    let (store, tasks) = tokio::join!(
        timeout(READY_BUDGET, state.store.ping(Utc::now())),
        timeout(READY_BUDGET, state.supervisor.task_counts()),
    );

    let store = match store {
        Ok(Ok(())) => "ok",
        Ok(Err(PingError::Read(e))) => {
            tracing::warn!(error = %e, "readiness: store check failed");
            "read failed"
        }
        Ok(Err(PingError::Write(e))) => {
            tracing::warn!(error = %e, "readiness: store check failed");
            "write failed"
        }
        Err(_) => {
            tracing::warn!("readiness: store check timed out");
            "timed out"
        }
    };

    let tasks = match tasks {
        Ok(counts) => Some(counts),
        Err(_) => {
            tracing::info!("readiness: supervisor busy; task counts unknown");
            None
        }
    };

    // Its own lock, written once at the end of an `apply`, so this never
    // waits on a reload the way `task_counts` can.
    let targets_not_running = state.supervisor.not_running().await.len();

    let ready = store == "ok" && tasks.is_none_or(|c| c.stopped == 0) && targets_not_running == 0;
    Readiness {
        status: if ready { "ready" } else { "not_ready" },
        store,
        tasks,
        targets_not_running,
    }
}

/// `GET /api/ready`: 200 with the `Readiness` body when ready, else 503.
pub async fn ready(State(state): State<AppState>) -> axum::response::Response {
    let readiness = check(&state).await;
    let status = if readiness.is_ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(readiness)).into_response()
}
