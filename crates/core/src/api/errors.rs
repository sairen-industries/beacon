//! Shared mapping from internal errors to HTTP responses.
//!
//! Rationale: three endpoints previously each carried a near-identical copy of
//! this logic. Exhaustive matching kept them compiling in step, but not
//! behaving in step — one copy had already gained a special case the others
//! lacked. One definition means a change to the policy applies everywhere.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tracing::error;

use crate::config::ConfigError;
use crate::store::StoreError;

/// Map a config error to a response, logging anything that must not be
/// returned.
///
/// `Read`, `Parse`, `Write` and `StaleFile` carry the config file's path, which
/// an HTTP caller has no business seeing; the operator reads it in the logs.
/// The remaining variants are validation messages written for the customer.
pub fn config_error_response(endpoint: &str, err: ConfigError) -> (StatusCode, String) {
    match err {
        // `Parse` is a 500, not a 400: a malformed config file on disk is a
        // server-side data problem, and the request that surfaced it may be
        // perfectly well formed. An earlier version returned 400 here while
        // already returning a generic "internal error" body, which sent
        // customers looking at their request rather than their config file.
        ConfigError::Read(_, _) | ConfigError::Parse(_, _) | ConfigError::Write(_, _) => {
            error!(endpoint, error = %err, "config operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error; see the daemon logs".into(),
            )
        }
        ConfigError::StaleFile(_) => {
            error!(endpoint, error = %err, "config changed on disk");
            (
                StatusCode::CONFLICT,
                "config file changed on disk since it was read; reload and retry".into(),
            )
        }
        // 404: only reachable from the target write paths, where the name in
        // the request genuinely does not exist. `/api/settings` cannot produce
        // this variant today.
        ConfigError::UnknownTarget(ref name) => {
            (StatusCode::NOT_FOUND, format!("no target named '{name}'"))
        }
        ConfigError::NoTargets => (StatusCode::BAD_REQUEST, err.to_string()),
        ConfigError::Target(_, _) => (StatusCode::BAD_REQUEST, err.to_string()),
    }
}

/// Map a store error to a response, logging the detail.
pub fn store_error_response(endpoint: &str, err: &StoreError) -> (StatusCode, String) {
    error!(endpoint, error = %err, "store query failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal error; see the daemon logs".into(),
    )
}

/// The JSON 404 every `/api/*` path answers with when there is nothing
/// there: an unmatched path, or a target id that is not configured.
pub fn json_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        r#"{"error":"not found"}"#,
    )
        .into_response()
}
