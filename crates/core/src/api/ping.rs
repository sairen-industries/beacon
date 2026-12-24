//! The heartbeat check-in endpoint: `/ping/{token}` and `/ping/{token}/fail`.
//!
//! Rationale: a heartbeat target is watched by the job calling BEACON, not
//! by BEACON calling out. The job holds only its heartbeat token, never the
//! API token, so these routes sit outside `/api` and its bearer check; the
//! heartbeat token is the secret.
//!
//! The lookup hashes the path token and compares it with each published
//! heartbeat target's hash, so raw secrets are never compared and no index
//! of its own has to follow reloads. An unknown or malformed token is the
//! same empty 404 on both routes for GET, POST and HEAD, and any other
//! method is the router's empty 405 whether or not a target holds the
//! token, so a probe for tokens learns nothing. Logs name the target,
//! never the token.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;

use super::AppState;
use crate::domain::{Address, HeartbeatToken};
use crate::store::CheckInKind;

/// The most a `/fail` reason keeps, in bytes.
const MAX_REASON_BYTES: usize = 1024;

/// GET/POST/HEAD /ping/{token} (and a trailing slash): record an Ok.
pub async fn ok(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    check_in(&state, &token, CheckInKind::Ok, None).await
}

/// GET/POST/HEAD /ping/{token}/fail (and a trailing slash): record a Fail;
/// a POST body is the reason.
pub async fn fail(
    State(state): State<AppState>,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let reason = fail_reason(&body);
    check_in(&state, &token, CheckInKind::Fail, reason.as_deref()).await
}

/// Any other path under /ping: the same empty 404.
pub async fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// The reason a job sent: lossy UTF-8, control characters (newlines, tabs,
/// escapes) replaced by spaces, runs of spaces collapsed to one, trimmed,
/// cut to at most 1024 bytes on a char boundary; None when empty.
///
/// One line of plain text, so an alert's subject or a webhook's headline
/// built from it cannot be split or forged. Other whitespace (such as a
/// Unicode line separator) counts as a space for the same reason.
pub fn fail_reason(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let mut line = String::with_capacity(text.len().min(MAX_REASON_BYTES * 4));
    for c in text.chars() {
        let c = if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        };
        if c == ' ' && (line.is_empty() || line.ends_with(' ')) {
            continue;
        }
        line.push(c);
    }

    let mut end = line.len().min(MAX_REASON_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line.truncate(end);
    let reason = line.trim_end();
    (!reason.is_empty()).then(|| reason.to_string())
}

/// Record one check-in for the target holding `raw`, or the empty 404.
async fn check_in(
    state: &AppState,
    raw: &str,
    kind: CheckInKind,
    reason: Option<&str>,
) -> Response {
    // A malformed token cannot belong to any target: skip the scan.
    let Ok(token) = HeartbeatToken::parse(raw) else {
        return not_found().await;
    };
    let hash = token.hash();
    let Some(name) = holder_of(state, &hash).await else {
        return not_found().await;
    };

    match state
        .store
        .record_checkin(&hash, kind, reason, Utc::now())
        .await
    {
        Ok(()) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "OK\n",
        )
            .into_response(),
        Err(e) => {
            tracing::error!(target_name = %name, error = %e, "recording a check-in failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "store unavailable\n",
            )
                .into_response()
        }
    }
}

/// The name of the published heartbeat target whose token hashes to `hash`.
async fn holder_of(state: &AppState, hash: &str) -> Option<String> {
    let targets = state.targets.read().await;
    targets.iter().find_map(|target| match &target.address {
        Address::Heartbeat { token } => (token.hash() == hash).then(|| target.name.clone()),
        Address::Url(_) | Address::Host { .. } => None,
    })
}
