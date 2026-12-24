//! `GET /api/plugins`: every registered plugin's UI manifest.
//!
//! Rationale: the dashboard shell learns what to render from the API, not
//! from hardcoded knowledge of any plugin. A plugin's `UiManifest` (nav
//! label and settings schema) is what the shell reads about a plugin at run
//! time; each metric's card and detail on the target page come from the UI's
//! metric views, checked at build time against `metrics.json`. Serving the
//! manifest as JSON is what lets the shell stay generic while
//! `crates/beacon/src/wiring.rs`'s registry decides which plugins actually
//! exist in this build.

use axum::extract::State;
use axum::Json;

use crate::api::AppState;
use crate::plugin::UiManifest;

/// Every registered plugin's manifest, in registration order.
pub async fn list(State(state): State<AppState>) -> Json<Vec<UiManifest>> {
    Json(state.plugins.iter().map(|p| p.ui()).collect())
}
