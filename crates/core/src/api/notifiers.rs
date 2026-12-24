//! Send a test alert through every configured notifier.
//!
//! Rationale (row 5.5): a mistyped SMTP host or a dead webhook is otherwise
//! found at the first real outage, when the alert does not arrive. A test
//! alert proves each channel works now, and reports each channel's own
//! result so one broken channel cannot hide behind a working one.

use axum::extract::State;
use axum::Json;
use chrono::Utc;
use serde::Serialize;

use crate::api::AppState;
use crate::notify::AlertEvent;

/// One notifier's result for a test alert.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TestResult {
    /// The notifier's kind, e.g. "webhook" or "email".
    pub kind: String,
    /// The host it delivers to, so the user can tell which one it is.
    pub host: Option<String>,
    /// Whether the test alert was delivered.
    pub ok: bool,
    /// The delivery error, when `ok` is false. Never contains a secret:
    /// `NotifyError`'s text names the notifier and the transport problem.
    pub error: Option<String>,
}

/// `POST /api/notifiers/test`: one `AlertEvent::test` through each notifier
/// in the current set, one result per notifier in the set's order.
///
/// Sent one after another: `beacon-core` has no `futures` dependency for
/// `join_all`, and a test is a rare, person-initiated request. Nothing is
/// read from or written to the store, so a test alert cannot pace, hold or
/// stand in for a real one.
pub async fn test(State(state): State<AppState>) -> Json<Vec<TestResult>> {
    let notifiers = state.supervisor.notifiers().snapshot();
    let event = AlertEvent::test(Utc::now());
    let mut results = Vec::with_capacity(notifiers.len());
    for notifier in notifiers.iter() {
        let outcome = notifier.send(&event).await;
        if let Err(e) = &outcome {
            tracing::warn!(notifier = notifier.name(), error = %e, "test alert failed");
        }
        results.push(TestResult {
            kind: notifier.name().to_string(),
            host: notifier.host(),
            ok: outcome.is_ok(),
            error: outcome.err().map(|e| e.to_string()),
        });
    }
    Json(results)
}
