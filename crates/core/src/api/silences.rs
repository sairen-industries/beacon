//! Create, list and end silences.
//!
//! Rationale (row 5.4): a planned deploy should not page anyone, and
//! switching a channel off for it risks leaving it off. A silence holds
//! alarms for one target, or all, for a bounded time and then lets them
//! through. It is capped at seven days, because a forgotten silence quietly
//! switches monitoring off.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

use crate::api::errors::{json_not_found, store_error_response};
use crate::api::AppState;
use crate::domain::Target;
use crate::store::{NewSilence, Silence, StoreError};

/// The longest silence the API accepts.
pub const MAX_SILENCE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// A silence as the API reports it.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SilenceView {
    /// Row id, for `DELETE /api/silences/{id}`.
    pub id: i64,
    /// Target name, or null for every target.
    pub target: Option<String>,
    /// RFC 3339, UTC.
    pub starts_at: String,
    /// RFC 3339, UTC; exclusive.
    pub ends_at: String,
    /// Why, as given by whoever created it.
    pub reason: Option<String>,
    /// "active" or "upcoming".
    pub status: String,
}

/// A silence as the GUI submits it.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SilenceInput {
    /// Target name; null or absent silences every target.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub target: Option<String>,
    /// RFC 3339 with any offset; absent means now.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub starts_at: Option<String>,
    /// RFC 3339 with any offset. Give this or `duration`, not both.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub ends_at: Option<String>,
    /// A humantime duration such as "1h"; used when `ends_at` is absent.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub duration: Option<String>,
    /// Why; at most 200 characters.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
}

/// The longest reason the API accepts, in characters.
const MAX_REASON: usize = 200;

/// `GET /api/silences`: active and upcoming silences, soonest first.
pub async fn list(State(state): State<AppState>) -> Response {
    let now = Utc::now();
    match state.store.silences(now).await {
        Ok(silences) => {
            let targets = state.targets.read().await;
            let views: Vec<SilenceView> = silences.iter().map(|s| view(s, &targets, now)).collect();
            Json(views).into_response()
        }
        Err(e) => store_error_response("GET /api/silences", &e).into_response(),
    }
}

/// `POST /api/silences`: validate, store, and return the silence with 201.
///
/// Every check runs before the store is touched, so a refused request
/// stores nothing.
pub async fn create(State(state): State<AppState>, Json(input): Json<SilenceInput>) -> Response {
    let now = Utc::now().trunc_subsecs(0);
    let new = {
        let targets = state.targets.read().await;
        match validate(input, &targets, now) {
            Ok(new) => new,
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        }
    };
    match state.store.add_silence(&new).await {
        Ok(silence) => {
            let targets = state.targets.read().await;
            (StatusCode::CREATED, Json(view(&silence, &targets, now))).into_response()
        }
        Err(e) => store_error_response("POST /api/silences", &e).into_response(),
    }
}

/// `DELETE /api/silences/{id}`: end an active silence now, or cancel an
/// upcoming one. 404 when it has already ended or never existed.
pub async fn end(State(state): State<AppState>, Path(id): Path<i64>) -> Response {
    match state.store.end_silence(id, Utc::now()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(StoreError::NotFound(_)) => json_not_found(),
        Err(e) => store_error_response("DELETE /api/silences/{id}", &e).into_response(),
    }
}

/// Turn a request into a silence to store, or the 400 message saying why
/// not. Times are cut to whole seconds first, as the store keeps them, so
/// what is checked is what is stored.
fn validate(
    input: SilenceInput,
    targets: &[Target],
    now: DateTime<Utc>,
) -> Result<NewSilence, String> {
    let target = match input.target {
        None => None,
        Some(name) => match targets.iter().find(|t| t.name == name) {
            Some(t) => Some(t.id.clone()),
            None => return Err(format!("no target named '{name}'")),
        },
    };

    let starts_at = match input.starts_at {
        Some(raw) => timestamp("starts_at", &raw)?,
        None => now,
    };
    let ends_at = match (input.ends_at, input.duration) {
        (Some(raw), None) => timestamp("ends_at", &raw)?,
        (None, Some(raw)) => {
            let length = humantime::parse_duration(&raw)
                .ok()
                .and_then(|d| chrono::Duration::from_std(d).ok())
                .ok_or_else(|| format!("duration '{raw}' is not a duration such as 1h"))?;
            starts_at
                .checked_add_signed(length)
                .ok_or_else(|| format!("duration '{raw}' is too long"))?
                .trunc_subsecs(0)
        }
        _ => return Err("give exactly one of ends_at and duration".into()),
    };

    if ends_at <= starts_at {
        return Err("ends_at must be after starts_at".into());
    }
    if ends_at <= now {
        return Err("ends_at must be in the future".into());
    }
    let max = chrono::Duration::from_std(MAX_SILENCE).unwrap_or(chrono::Duration::MAX);
    if ends_at - starts_at > max {
        return Err("a silence can last at most 7 days".into());
    }
    if let Some(reason) = &input.reason {
        if reason.chars().count() > MAX_REASON {
            return Err(format!("reason is longer than {MAX_REASON} characters"));
        }
    }

    Ok(NewSilence {
        target,
        starts_at,
        ends_at,
        reason: input.reason,
        created_at: now,
    })
}

/// Parse an RFC 3339 timestamp with any offset into whole seconds of UTC.
fn timestamp(field: &str, raw: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(raw)
        .map(|t| t.with_timezone(&Utc).trunc_subsecs(0))
        .map_err(|_| format!("{field} '{raw}' is not an RFC 3339 time"))
}

/// A stored silence as the API reports it. A target id that no configured
/// target has any more is shown as the id, so the silence can still be
/// seen and ended.
fn view(silence: &Silence, targets: &[Target], now: DateTime<Utc>) -> SilenceView {
    let target = silence.target.as_ref().map(|id| {
        targets
            .iter()
            .find(|t| &t.id == id)
            .map_or_else(|| id.0.clone(), |t| t.name.clone())
    });
    let status = if silence.starts_at <= now {
        "active"
    } else {
        "upcoming"
    };
    SilenceView {
        id: silence.id,
        target,
        starts_at: silence.starts_at.to_rfc3339(),
        ends_at: silence.ends_at.to_rfc3339(),
        reason: silence.reason.clone(),
        status: status.into(),
    }
}
