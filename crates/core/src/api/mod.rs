//! HTTP API over the running daemon.
//!
//! Rationale: the GUI is one consumer of this API, not the other way round.
//! Every response is built so that no credential can leave the process:
//! target URLs are redacted, and webhook URLs are never returned at all.

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{any, get, post};
use axum::Router;
use tokio::sync::RwLock;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::config::writer::ConfigGuard;
use crate::domain::Target;
use crate::plugin::Plugin;
use crate::store::Store;

pub mod backoff;
pub mod errors;
pub mod incidents;
pub mod metrics;
pub mod notifiers;
pub mod ping;
pub mod plugins;
pub mod ready;
pub mod reports;
pub mod settings;
pub mod silences;
pub mod status;
pub mod targets;
#[cfg(feature = "ts")]
pub mod typegen;
pub mod uptime;

/// The built SPA, embedded so the container ships one file.
///
/// `ui/dist` is committed (see build.rs) so this succeeds even on a machine
/// with no Node toolchain; the embed macro reads whatever is on disk at
/// compile time, which is either the freshly rebuilt assets or the committed
/// fallback.
#[derive(rust_embed::Embed)]
#[folder = "../../ui/dist"]
struct Assets;

/// Serve an embedded asset, falling back to index.html for client-side routes.
///
/// The SPA is a hash router (see ui/src/main.ts): every path beyond the
/// bundled asset files is a client-side route, not a server resource, so an
/// unmatched path still returns the app shell rather than a 404 — the same
/// contract a real single-page app gets from a static file server configured
/// for history-mode routing.
///
/// `/api/*` is excluded from that fallback: it is never a client-side route,
/// so a typo'd or unimplemented API path gets a small JSON 404 instead of a
/// 200 with an HTML body. A script or client library hitting a bad endpoint
/// can then tell the request failed instead of parsing a page as data.
///
/// That 404 is normally answered before this function is reached: `router`
/// registers catch-all routes for `/api`, `/api/` and `/api/*` inside the
/// token-gated router, so an unmatched API path needs the token like a real
/// one. What still arrives here is a path that matches no route at all but
/// reads as `/api` once its leading slashes are trimmed, such as
/// `//api/status`. It gets the same JSON 404 whether or not the route
/// exists, so it shows nothing about the route map.
///
/// `/ping/*` never falls back to the GUI either: `router` nests it with a
/// fallback of its own, so a mistyped check-in path is an empty 404 that
/// fails a job's `curl -f`, never a 200 that reads as a check-in.
async fn serve_asset(uri: axum::http::Uri) -> axum::response::Response {
    let path = uri.path().trim_start_matches('/');

    if path == "api" || path.starts_with("api/") {
        return errors::json_not_found();
    }

    let requested = if path.is_empty() { "index.html" } else { path };

    // The mime type must come from whichever file is actually served, not
    // from the requested path: a hash-router path like "/targets/foo" has no
    // extension of its own and falls back to index.html, which is HTML, not
    // `application/octet-stream`. Getting this backwards makes the browser
    // refuse to render the fallback as a page at all.
    let (served, content) = match Assets::get(requested) {
        Some(content) => (requested, content),
        None => match Assets::get("index.html") {
            Some(content) => ("index.html", content),
            None => return (StatusCode::NOT_FOUND, "not found").into_response(),
        },
    };

    let mime = mime_guess::from_path(served).first_or_octet_stream();
    (
        [
            (axum::http::header::CONTENT_TYPE, mime.as_ref()),
            (axum::http::header::CACHE_CONTROL, cache_control(served)),
        ],
        content.data,
    )
        .into_response()
}

/// How long a browser may keep an embedded file, chosen from the file
/// actually served, never the requested path.
///
/// Everything under `assets/` has a content hash in its name, so it never
/// changes under that name and is cached for a year without revalidating.
/// The page itself (`index.html`, and any other unhashed file) is
/// revalidated on every load, so after an upgrade the browser picks up the
/// new page, and through it the new hashed assets, without a forced reload.
/// An old hashed name that the new build no longer has falls back to
/// `index.html`, which is why the served path decides: that fallback must
/// not be cached as immutable.
fn cache_control(served: &str) -> &'static str {
    if served.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// Shared state for every handler.
///
/// All seven fields are defined here even though the read endpoints use only
/// some of them: Task 5's write handlers need the rest, and defining the
/// struct once keeps this task's tests compiling when they land.
#[derive(Clone)]
pub struct AppState {
    /// Probe history and target state.
    pub store: Arc<dyn Store>,
    /// The currently configured targets, replaced on reload.
    pub targets: Arc<RwLock<Vec<Target>>>,
    /// Shared bearer token; `None` means the server is loopback-only.
    pub token: Option<String>,
    /// Writes targets back to the config file.
    pub writer: Arc<crate::config::writer::ConfigWriter>,
    /// Owns the running probe tasks; applies reloads.
    pub supervisor: Arc<crate::supervisor::Supervisor>,
    /// Path to the config file, re-read on every reload.
    pub config_path: std::path::PathBuf,
    /// Every plugin the registry built at startup, in registration order.
    /// `GET /api/plugins` serves each one's `UiManifest` from this list — the
    /// dashboard shell learns what to render from the API, not from
    /// hardcoded knowledge of any plugin.
    pub plugins: Arc<Vec<Arc<dyn Plugin>>>,
    /// Bearer token that unlocks `/metrics` only, so a scraper never holds
    /// the API token. `None` or empty: `/metrics` accepts the API token alone.
    pub metrics_token: Option<String>,
    /// Read-only bearer token that unlocks only the GET endpoints used by the
    /// `#/display` wall screen. Never unlocks `/api/settings`,
    /// `/api/targets/{id}/config`, `/metrics`, or any mutation.
    pub display_token: Option<String>,
    /// `[store] retention`: how much history the hourly prune keeps from now
    /// on. Read once at startup, as the prune timer reads it. `/api/reports`
    /// counts time before now minus this as unmeasured, since its changes
    /// may have been pruned, and also time before the oldest kept probe,
    /// since an earlier, smaller retention may have pruned further.
    pub retention: std::time::Duration,
}

/// Headers every response carries, lowercase names. The layer and the tests
/// both read this list.
pub const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-frame-options", "DENY"),
    (
        "content-security-policy",
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; \
         connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
         frame-ancestors 'none'",
    ),
];

/// Every `/api` path that answers without the token. Exact paths: nothing
/// under them is public. `require_token` reads this list, and
/// `tests/api_paths_need_the_token.rs` pins it.
pub const PUBLIC_API_PATHS: &[&str] = &["/api/health", "/api/ready"];

/// Assemble the full router: the token-gated `/api/*` routes, `/metrics`
/// behind its own `require_metrics_token` layer, the heartbeat check-ins at
/// `/ping/*` with no bearer check, and the GUI's static assets.
///
/// The gated `/api` router ends in catch-all routes for `/api`, `/api/` and
/// `/api/{*rest}`, each answering the JSON 404. They are inside the token
/// layer on purpose: without the token an unmatched path is 401 like a real
/// route, so the 404 cannot be used to learn which paths exist. With the
/// token, or with none configured, an unmatched path is the JSON 404 it
/// always was. A real route still wins over the catch-all, and `/api/` has
/// its own route because a catch-all does not match an empty remainder. The
/// rule this keeps is that whatever is registered in the `/api` router is
/// behind the token; `PUBLIC_API_PATHS` lists the exceptions.
///
/// The auth layer is applied to the `/api` routes before they are merged with
/// the asset fallback, not to the router as a whole. `Router::layer` wraps a
/// router's fallback along with its routes (see axum's `RouterInner::layer`),
/// so applying it after `.fallback(serve_asset)` would put the GUI shell
/// itself behind the bearer token — with no login page to collect one, that
/// would make the dashboard unreachable from a plain browser tab whenever a
/// token is configured.
///
/// Both auth layers back off an address that presents wrong tokens (see
/// `backoff`): `router` gives them a new table on the system clock, and a
/// restart clears it. `/ping/*` is outside both layers and is never counted
/// or refused: a heartbeat token is too long to guess, and a refused
/// check-in would be a false Down for a job that ran.
///
/// The `SECURITY_HEADERS` layers go the other way: they wrap the finished
/// router, outermost, so they cover the asset fallback, the SPA shell, JSON
/// 404s and the 401 and 429 that the auth layers return, not just matched
/// routes. A header set on some responses only protects nothing, since a
/// browser can be pointed at whichever response lacks it. There is no
/// `Strict-Transport-Security`: BEACON serves plain HTTP, and HSTS is the job
/// of the TLS-terminating reverse proxy in front of it.
pub fn router(state: AppState) -> Router {
    router_with_backoff(state, Arc::new(backoff::Backoff::new()))
}

/// The full router over the given table, for tests that move its clock.
/// Both auth layers share the one table, so wrong tokens on `/api` and on
/// `/metrics` count together against an address.
pub fn router_with_backoff(state: AppState, backoff: Arc<backoff::Backoff>) -> Router {
    let auth = AuthState {
        token: state.token.clone(),
        metrics_token: state.metrics_token.clone(),
        display_token: state.display_token.clone(),
        backoff,
    };
    let api = Router::new()
        .route("/api/health", get(status::health))
        .route("/api/ready", get(ready::ready))
        .route("/api/status", get(status::status))
        .route("/api/settings", get(settings::get).put(settings::put))
        .route("/api/targets", get(status::targets).post(targets::create))
        .route("/api/targets/probe-exporter", post(targets::probe_exporter))
        .route("/api/targets/probe-url", post(targets::probe_url))
        .route(
            "/api/targets/{id}",
            axum::routing::put(targets::update).delete(targets::delete),
        )
        .route("/api/targets/{id}/config", get(targets::config))
        .route("/api/targets/{id}/history", get(status::history))
        .route("/api/targets/{id}/series", get(status::series))
        .route("/api/targets/{id}/signals", get(status::signals))
        .route("/api/targets/{id}/analysts", get(status::analysts))
        .route("/api/targets/{id}/uptime", get(uptime::target_uptime))
        .route("/api/notifiers/test", post(notifiers::test))
        .route("/api/silences", get(silences::list).post(silences::create))
        .route("/api/silences/{id}", axum::routing::delete(silences::end))
        .route("/api/plugins", get(plugins::list))
        .route("/api/signals", get(status::recent_signals))
        .route("/api/uptime", get(status::uptime))
        .route("/api/incidents", get(incidents::incidents))
        .route("/api/incidents/answer", post(incidents::answer))
        .route("/api/timeline", get(incidents::timeline))
        .route("/api/reports", get(reports::reports))
        // Every other path under `/api`, so that it sits behind the token
        // check like a real route: see this function's doc.
        .route("/api", any(api_not_found))
        .route("/api/", any(api_not_found))
        .route("/api/{*rest}", any(api_not_found))
        .layer(axum::middleware::from_fn_with_state(
            auth.clone(),
            require_token,
        ));

    // `/metrics` sits outside `/api` (the path scrapers expect by default),
    // behind its own layer that also accepts the metrics token, in a router
    // of its own so that layer does not wrap the asset fallback.
    let metrics = Router::new()
        .route("/metrics", get(metrics::metrics))
        .layer(axum::middleware::from_fn_with_state(
            auth,
            require_metrics_token,
        ));
    let api = api.merge(metrics);

    // `/ping` is a job's check-in, outside `/api` and its bearer check: the
    // heartbeat token in the path is the secret. Nested so its own fallback
    // catches every other path under `/ping` with the same empty 404, never
    // the GUI shell, which a job's `curl -f` would read as a check-in. The
    // body limit bounds a `/fail` reason; larger is a 413.
    let ping = Router::new()
        .route("/{token}", get(ping::ok).post(ping::ok))
        .route("/{token}/", get(ping::ok).post(ping::ok))
        .route("/{token}/fail", get(ping::fail).post(ping::fail))
        .route("/{token}/fail/", get(ping::fail).post(ping::fail))
        .fallback(ping::not_found)
        .layer(DefaultBodyLimit::max(10 * 1024));
    // A nest matches `/ping` and `/ping/<more>` but not `/ping/` itself,
    // so that one path is routed to the same 404 by hand.
    let api = api
        .nest("/ping", ping)
        .route("/ping/", any(ping::not_found));

    let mut app = api.fallback(serve_asset).with_state(state);
    for &(name, value) in SECURITY_HEADERS {
        app = app.layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        ));
    }
    app
}

/// The JSON 404 for a path under `/api` that matches no other route. It is
/// registered inside the token-gated router, so it is only reached with the
/// token, or when none is configured.
async fn api_not_found() -> axum::response::Response {
    errors::json_not_found()
}

/// What the two auth layers read: the tokens, and the one back-off table
/// they share. A state of their own, so `AppState` keeps its fields.
#[derive(Clone)]
struct AuthState {
    token: Option<String>,
    metrics_token: Option<String>,
    display_token: Option<String>,
    backoff: Arc<backoff::Backoff>,
}

/// Exact GET paths unlocked by the read-only display token.
const DISPLAY_READ_PATHS: &[&str] = &[
    "/api/status",
    "/api/incidents",
    "/api/timeline",
    "/api/uptime",
    "/api/silences",
];

/// Whether `path` is on the strict read-only allowlist for `BEACON_DISPLAY_TOKEN`.
fn is_display_read_path(path: &str) -> bool {
    if DISPLAY_READ_PATHS.contains(&path) {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/api/targets/") {
        if let Some(id) = rest
            .strip_suffix("/series")
            .or_else(|| rest.strip_suffix("/uptime"))
        {
            return !id.is_empty() && !id.contains('/');
        }
    }
    false
}

/// Reject requests without the configured bearer token, and back off an
/// address that keeps presenting wrong ones.
///
/// When no token is configured the server binds loopback only, so this
/// layer is a no-op by design rather than an omission. Otherwise, in order:
///
/// 1. A path in `PUBLIC_API_PATHS`, matched exactly, passes. It is never
///    counted and never refused, whatever token is attached and even while
///    its address is refused: the container health check depends on it.
/// 2. A request that presents no token is 401. No header, another scheme
///    or an empty credential is not a guess, so it is never counted, and
///    it is 401, never 429, even while its address is refused.
/// 3. The token is compared in constant time, so it cannot be recovered by
///    timing. This always runs, so the time taken does not show whether the
///    address is refused.
/// 4. `Backoff::judge` decides under one lock: 429 with `Retry-After` while
///    the address is refused, whatever the comparison said; otherwise the
///    correct token passes, and a wrong one is counted and answered 401.
async fn require_token(
    axum::extract::State(auth): axum::extract::State<AuthState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let Some(expected) = auth.token.as_deref() else {
        return next.run(req).await;
    };
    if PUBLIC_API_PATHS.contains(&req.uri().path()) {
        return next.run(req).await;
    }

    let provided = bearer(&req);
    if provided.is_empty() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let api_ok = token_matches(provided, expected);
    let display_matches = auth
        .display_token
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .is_some_and(|display| token_matches(provided, display));
    let display_ok = display_matches
        && req.method() == axum::http::Method::GET
        && is_display_read_path(req.uri().path());
    match refusal(&auth.backoff, &req, provided, api_ok | display_ok, "api") {
        Some(refused) => refused,
        None => next.run(req).await,
    }
}

/// Accept the metrics token or the API token on `/metrics`; open when
/// neither is configured (the server is then loopback-only).
///
/// An empty metrics token counts as none: `BEACON_METRICS_TOKEN=` arrives as
/// `Some("")`, and a request with no `Authorization` header presents "" too,
/// so honouring it would open `/metrics` to anyone.
///
/// The metrics token unlocks this route alone: `require_token` on `/api`
/// never consults it, so a scraper's credential cannot read or edit
/// anything else. Both comparisons always run, so the time taken does not
/// reveal which token (if either) was close.
///
/// A wrong token here is backed off as on `/api`, in the same order (see
/// `require_token`) and against the same count: a request with no token is
/// 401 and never counted, and a refused address is 429 with either token.
async fn require_metrics_token(
    axum::extract::State(auth): axum::extract::State<AuthState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let api = auth.token.as_deref();
    let metrics = auth.metrics_token.as_deref().filter(|t| !t.is_empty());
    if api.is_none() && metrics.is_none() {
        return next.run(req).await;
    }

    let provided = bearer(&req);
    if provided.is_empty() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let api_ok = api.is_some_and(|expected| token_matches(provided, expected));
    let metrics_ok = metrics.is_some_and(|expected| token_matches(provided, expected));
    match refusal(
        &auth.backoff,
        &req,
        provided,
        api_ok | metrics_ok,
        "metrics",
    ) {
        Some(refused) => refused,
        None => next.run(req).await,
    }
}

/// Put one request that presented a token to the back-off table. `None`
/// lets it through; otherwise this is the answer: 401 for a wrong token,
/// 429 while the address is refused, whether or not the token was correct.
///
/// The client is the peer address of the connection, which the daemon's
/// listener attaches as `ConnectInfo`. Without one, every request shares
/// `ClientKey::Unknown`: losing the address makes the back-off stricter,
/// never absent. No header is read for the address: a forwarded-for header
/// trusted wrongly would let a guesser choose their own.
///
/// A wrong token is logged once, when it is counted, and a refusal once,
/// when it starts: by the peer's IP as the connection reported it (not its
/// /64, not its port) and by `on`, which layer saw it. A repeat of a token
/// already counted and a refused request log nothing, so a stale dashboard
/// or a polling scraper cannot fill the log. No line carries the presented
/// token, a configured token, the `Authorization` header or the path.
fn refusal(
    backoff: &backoff::Backoff,
    req: &axum::extract::Request,
    provided: &str,
    correct: bool,
    on: &'static str,
) -> Option<axum::response::Response> {
    let peer = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|connect| connect.0.ip());
    match backoff.judge(backoff::ClientKey::of(peer), provided, correct) {
        backoff::Verdict::Allow => None,
        backoff::Verdict::Wrong { first, refusing } => {
            let addr = peer.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string());
            if first {
                tracing::warn!(addr = %addr, on, "wrong token presented");
            }
            if refusing {
                tracing::warn!(
                    addr = %addr,
                    on,
                    secs = backoff::REFUSAL.as_secs(),
                    "refusing tokens from this address"
                );
            }
            Some(StatusCode::UNAUTHORIZED.into_response())
        }
        backoff::Verdict::Refused { secs } => Some(too_many_wrong_tokens(secs)),
    }
}

/// The 429 for a refused address: when to come back, in `Retry-After` and
/// in words. It names no token and no path.
fn too_many_wrong_tokens(secs: u64) -> axum::response::Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [
            (axum::http::header::RETRY_AFTER, secs.to_string()),
            (
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_owned(),
            ),
        ],
        format!("too many wrong tokens from this address; retry in {secs} seconds"),
    )
        .into_response()
}

/// The `Bearer` credential of a request, or "" when absent or another scheme.
fn bearer(req: &axum::extract::Request) -> &str {
    req.headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
}

/// Constant-time token comparison: length first, then a byte-wise fold
/// that does not short-circuit. `require_token` and
/// `require_metrics_token` both use it.
///
/// An empty `expected` matches nothing. A request with no `Authorization`
/// header presents "" (see `bearer`), so an empty configured token would
/// otherwise admit every such request. The daemon already treats an empty
/// token as unset (`listen::configured_token`); this is the same rule held
/// here too, so the gate fails closed whoever builds the `AppState`.
fn token_matches(provided: &str, expected: &str) -> bool {
    !expected.is_empty()
        && provided.len() == expected.len()
        && provided
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Re-read the config from disk and apply it to the supervisor.
///
/// Goes through the same `Config::load` + `into_targets` path the daemon uses
/// at startup, so the GUI inherits every validation rule rather than growing a
/// second validator that drifts.
///
/// Demands the config lock, so two reloads (or a reload and an edit) cannot
/// interleave: without it two concurrent reloads race on the supervisor and
/// `state.targets`, and the last to publish wins whatever it read. The guard
/// must come from `state.writer.lock()`; the type accepts a guard from any
/// `ConfigWriter`, so that is by convention, not checked.
pub async fn reload(
    state: &AppState,
    _held: &ConfigGuard<'_>,
) -> Result<crate::supervisor::ApplyReport, crate::config::ConfigError> {
    let mut config = crate::config::Config::load(&state.config_path)?;
    crate::config::log_unknown_keys(&config.unknown_keys);
    config.apply_env();
    let notifier_section = config.notifier.clone();
    let (targets, errors) = config.into_targets();
    // Not "skipping": a `[target.scope]` mistake keeps the target
    // monitored, without a scope (`Config::into_targets`).
    for err in &errors {
        tracing::warn!(
            error = %err,
            "invalid target config during reload: the target is skipped, unless only its [target.scope] is wrong, which leaves it monitored without a scope"
        );
    }

    // C5: the same settings-key validation `main.rs` runs at startup must
    // also run here — a target edited or added through the GUI is exactly
    // as likely to carry a typo'd [target.settings.<plugin>.<metric>] key
    // as one hand-edited in the config file, and startup-only validation
    // would silently stop covering every reload after the first.
    crate::plugin::validate_settings_keys(&targets, &state.plugins);

    // Notifiers come from the same file, so a settings save or any other
    // reload applies a channel change without a restart. Swapped before
    // `apply`, whether or not any target changed: a reload that touched
    // only `[notifier]` must still reach every running task.
    let (built, warnings) = crate::notify::build(&notifier_section);
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    if built.is_empty() {
        tracing::warn!(
            "no notifiers configured; probes will be recorded but nothing will be alerted"
        );
    }
    state.supervisor.notifiers().replace(built);

    // The ids published before this reload, used below to tell a target
    // never published from one already published -- see the filter's
    // comment.
    let previously_published: std::collections::HashSet<crate::domain::TargetId> = state
        .targets
        .read()
        .await
        .iter()
        .map(|t| t.id.clone())
        .collect();

    let report = state.supervisor.apply(targets.clone()).await;

    // Publish every configured target, as a restart does (`main.rs`
    // publishes before it applies), with one exception: a target never
    // published before whose apply failed with `ShuttingDown` is left out,
    // since the daemon is going away and the write already answered 503.
    // A target whose build failed is published either way: still running
    // on an older definition (`Supervisor::apply`'s `build_failed_ids`
    // leaves its tasks alone), or configured but not running, which
    // `/api/status` reports from `Supervisor::not_running` with the reason,
    // rather than leaving it out of every list until the next restart.
    //
    // `report.failed` is keyed by target *name*, not `TargetId`; matched
    // against `previously_published`'s ids via `targets` (the freshly-parsed
    // list this round, not the stale `state.targets` snapshot) so the
    // name/id mismatch cannot silently produce the wrong verdict for a
    // target renamed in the same edit.
    let shutting_down: std::collections::HashSet<&str> = report
        .failed
        .iter()
        .filter(|(_, why)| matches!(why, crate::supervisor::ApplyFailure::ShuttingDown))
        .map(|(name, _)| name.as_str())
        .collect();
    let running: Vec<Target> = targets
        .into_iter()
        .filter(|t| {
            !shutting_down.contains(t.name.as_str()) || previously_published.contains(&t.id)
        })
        .collect();
    *state.targets.write().await = running;

    Ok(report)
}

/// Test-only router and request helpers, so an integration test can exercise
/// a real `axum::Router` — the same thing `main.rs` serves — without
/// hand-rolling `AppState` and a `oneshot` call in every test file.
///
/// Gated the same way `crate::testing` is: compiled for this crate's own
/// tests and for downstream integration tests via the `test-util` feature,
/// never shipped in a release build.
#[cfg(any(test, feature = "test-util"))]
#[allow(clippy::expect_used)]
pub mod test_support {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::Request;
    use tokio::sync::RwLock;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    use super::backoff::Backoff;
    use super::{router, router_with_backoff, AppState};
    use crate::config::writer::ConfigWriter;
    use crate::domain::Target;
    use crate::plugin::Plugin;
    use crate::store::Store;
    use crate::supervisor::Supervisor;
    use crate::testing::{scripted_metric_factory, FakeStore, StubPlugin};

    /// A router over caller-supplied parts, for tests that seed the store,
    /// configure targets, register specific plugins, or require a token.
    pub fn test_router_with(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        token: Option<String>,
    ) -> axum::Router {
        test_router_with_tokens(store, targets, plugins, token, None)
    }

    /// `test_router_with` plus a metrics token.
    pub fn test_router_with_tokens(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        token: Option<String>,
        metrics_token: Option<String>,
    ) -> axum::Router {
        full_test_router(
            store,
            targets,
            plugins,
            token,
            metrics_token,
            None,
            crate::config::StoreSection::default().retention,
            None,
        )
    }

    /// `test_router_with` plus a read-only display token.
    pub fn test_router_with_display_token(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        token: Option<String>,
        display_token: Option<String>,
    ) -> axum::Router {
        full_test_router(
            store,
            targets,
            plugins,
            token,
            None,
            display_token,
            crate::config::StoreSection::default().retention,
            None,
        )
    }

    /// `test_router_with_tokens` over the given table.
    pub fn test_router_with_backoff(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        token: Option<String>,
        metrics_token: Option<String>,
        backoff: Arc<Backoff>,
    ) -> axum::Router {
        full_test_router(
            store,
            targets,
            plugins,
            token,
            metrics_token,
            None,
            crate::config::StoreSection::default().retention,
            Some(backoff),
        )
    }

    /// `test_router_with`, no token, with `[store] retention` set to
    /// `retention` instead of the default, so a test can show the configured
    /// value (not the default) sets what `/api/reports` counts as pruned.
    pub fn test_router_with_retention(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        retention: std::time::Duration,
    ) -> axum::Router {
        full_test_router(store, targets, plugins, None, None, None, retention, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn full_test_router(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        token: Option<String>,
        metrics_token: Option<String>,
        display_token: Option<String>,
        retention: std::time::Duration,
        backoff: Option<Arc<Backoff>>,
    ) -> axum::Router {
        let factory = scripted_metric_factory(crate::domain::Outcome::Up { status: 200 });
        let config_path = std::env::temp_dir().join(format!("beacon-test-{}.toml", uuid_like()));

        let state = AppState {
            store: Arc::clone(&store),
            targets: Arc::new(RwLock::new(targets)),
            token,
            writer: Arc::new(ConfigWriter::new(config_path.clone())),
            supervisor: Arc::new(Supervisor::new(
                store,
                vec![],
                factory,
                CancellationToken::new(),
            )),
            config_path,
            plugins: Arc::new(plugins),
            metrics_token,
            display_token,
            retention,
        };

        match backoff {
            Some(backoff) => router_with_backoff(state, backoff),
            None => router(state),
        }
    }

    /// A router like `test_router_with`, with no token, over the supervisor
    /// it is given, for tests that drive the supervisor themselves and read
    /// what it reports through the API.
    pub fn test_router_with_supervisor(
        store: Arc<dyn Store>,
        targets: Vec<Target>,
        plugins: Vec<Arc<dyn Plugin>>,
        supervisor: Arc<Supervisor>,
    ) -> axum::Router {
        let config_path = std::env::temp_dir().join(format!("beacon-test-{}.toml", uuid_like()));

        let state = AppState {
            store,
            targets: Arc::new(RwLock::new(targets)),
            token: None,
            writer: Arc::new(ConfigWriter::new(config_path.clone())),
            supervisor,
            config_path,
            plugins: Arc::new(plugins),
            metrics_token: None,
            display_token: None,
            retention: crate::config::StoreSection::default().retention,
        };

        router(state)
    }

    /// A router with one registered plugin (`testing::StubPlugin`, id
    /// `web-vitals`) and no bearer token, for tests of routes that read the
    /// plugin registry.
    pub fn test_router_with_plugins() -> axum::Router {
        test_router_with(
            Arc::new(FakeStore::new()),
            Vec::new(),
            vec![Arc::new(StubPlugin)],
            None,
        )
    }

    /// A cheap process-unique suffix, avoiding a real UUID dependency just for
    /// a throwaway test config path that is never read.
    fn uuid_like() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{nanos}-{:?}", std::thread::current().id())
    }

    /// GET `path` against `app` and return the raw response, for a test to
    /// assert on status and decode the JSON body itself.
    pub async fn test_get(app: &axum::Router, path: &str) -> TestResponse {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router never fails to produce a response");

        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("response body reads");
        TestResponse { status, bytes }
    }

    /// POST an empty JSON object (`{}`) to `path` against `app` and return
    /// the raw response, like `test_get`.
    pub async fn test_post(app: &axum::Router, path: &str) -> TestResponse {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .expect("valid request"),
            )
            .await
            .expect("router never fails to produce a response");

        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("response body reads");
        TestResponse { status, bytes }
    }

    /// DELETE `path` against `app` and return the raw response, like
    /// `test_get`.
    pub async fn test_delete(app: &axum::Router, path: &str) -> TestResponse {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(path)
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router never fails to produce a response");

        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("response body reads");
        TestResponse { status, bytes }
    }

    /// A decoded test response: status plus a `.json()` helper.
    pub struct TestResponse {
        status: axum::http::StatusCode,
        bytes: axum::body::Bytes,
    }

    impl TestResponse {
        pub fn status(&self) -> axum::http::StatusCode {
            self.status
        }

        /// Parse the body as JSON.
        ///
        /// # Panics
        ///
        /// Panics if the body is not valid JSON for `T` — appropriate for a
        /// test helper, where a parse failure should fail the test loudly.
        pub fn json<T: serde::de::DeserializeOwned>(&self) -> T {
            serde_json::from_slice(&self.bytes).expect("response body is valid json")
        }

        /// The body as UTF-8 text, for asserting on plain-text error messages.
        ///
        /// # Panics
        ///
        /// Panics if the body is not valid UTF-8.
        pub fn text(&self) -> String {
            String::from_utf8(self.bytes.to_vec()).expect("response body is utf-8")
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
pub use test_support::{
    test_delete, test_get, test_router_with, test_router_with_plugins, test_router_with_retention,
};
