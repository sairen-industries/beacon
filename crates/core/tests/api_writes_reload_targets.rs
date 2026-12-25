//! A write must validate before touching the file, and a successful write must
//! take effect without a restart.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

async fn post(path: &str, body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn state_for(path: std::path::PathBuf) -> AppState {
    state_for_with_token(path, None)
}

fn state_for_with_token(path: std::path::PathBuf, token: Option<String>) -> AppState {
    state_for_full(path, token, CancellationToken::new())
}

fn state_for_full(
    path: std::path::PathBuf,
    token: Option<String>,
    cancel: CancellationToken,
) -> AppState {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(store, vec![], factory, cancel)),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

async fn put(path: &str, body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn get(path: &str, bearer: Option<&str>, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let mut req = axum::http::Request::builder().method("GET").uri(path);
    if let Some(token) = bearer {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let res = router(state)
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn a_valid_target_is_added_and_takes_effect_without_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();
    let state = state_for(path.clone());

    let (code, _) = post(
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 200);
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("web"), "target not written to the file");
    assert_eq!(
        state.targets.read().await.len(),
        2,
        "reload did not take effect"
    );
}

#[tokio::test]
async fn an_invalid_target_is_rejected_and_the_file_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();

    let (code, body) = post(
        "/api/targets",
        r#"{"name":"bad","url":"not a url at all"}"#,
        state_for(path.clone()),
    )
    .await;

    assert_eq!(code, 400, "invalid url must be rejected: {body}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before,
        "the file must not be touched by a rejected write"
    );
}

#[tokio::test]
async fn a_duplicate_name_is_rejected_by_the_existing_validator() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();

    let (code, _) = post(
        "/api/targets",
        r#"{"name":"api","url":"https://other.example.com/"}"#,
        state_for(path),
    )
    .await;

    assert_eq!(
        code, 409,
        "a name collision must be a conflict, not a silent overwrite"
    );
}

#[tokio::test]
async fn a_request_without_the_token_is_rejected_but_health_is_exempt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();
    let state = state_for_with_token(path, Some("secret-token".to_string()));

    let (code, _) = get("/api/status", None, state.clone()).await;
    assert_eq!(code, 401, "a request without the token must be rejected");

    let (code, _) = get("/api/status", Some("wrong-token"), state.clone()).await;
    assert_eq!(code, 401, "a request with the wrong token must be rejected");

    let (code, _) = get("/api/status", Some("secret-token"), state.clone()).await;
    assert_eq!(code, 200, "the correct token must be accepted");

    let (code, _) = get("/api/health", None, state).await;
    assert_eq!(
        code, 200,
        "/api/health must be exempt from auth for container healthchecks"
    );
}

#[tokio::test]
async fn a_write_during_shutdown_is_saved_but_reported_as_unavailable_not_ok() {
    // `ApplyReport.failed` conflates two different failures: a metric prober
    // that could not be built (not retryable) and a supervisor that is shutting
    // down (retryable). This test pins the shutting-down case: the config
    // write itself must still succeed (the file is the source of truth and a
    // reload is expected once the daemon is back up), but the HTTP response
    // must not claim success when the target did not actually start.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();
    let state = state_for_full(path.clone(), None, cancel);

    let (code, body) = post(
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state,
    )
    .await;

    assert_eq!(
        code, 503,
        "a write during shutdown must not report success: {body}"
    );
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.contains("web"),
        "the write must still be saved to disk"
    );
}

#[tokio::test]
async fn a_target_the_supervisor_could_not_start_is_not_listed_as_configured() {
    // A write can pass validation and land on disk yet the supervisor still
    // refuses to start it (here: shutting down). The write's own response
    // already reports this as 503, but `state.targets` must not additionally
    // claim the target is configured — GET /api/targets listing it as
    // "unknown" would be indistinguishable from "not yet probed", which is
    // the exact "customer believes they are monitored and is not" failure
    // this product exists to prevent.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();
    let state = state_for_full(path, None, cancel);

    let (code, _) = post(
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 503);

    let (code, body) = get("/api/targets", None, state).await;
    assert_eq!(code, 200);
    assert!(
        !body.contains("web"),
        "a target the supervisor refused to start must not be listed as configured: {body}"
    );
}

#[tokio::test]
async fn a_target_that_was_already_running_stays_listed_after_a_failing_reload() {
    // The inverse of the test above: a target that was already running, then
    // hit by a *transient* build failure on some later reload, must stay
    // listed. `Supervisor::apply`'s `build_failed_ids` protection (fixed
    // separately) already leaves its task running untouched in that case; if
    // `reload()` still filtered it out of `state.targets` here, the result
    // would be the exact inverse of the failure this module's doc warns
    // about — monitored, but invisible in the dashboard, with recorded probe
    // rows that have no configured target to attach to.
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let fail_next = Arc::new(AtomicBool::new(false));
    let fail_next_for_factory = Arc::clone(&fail_next);
    let factory: MetricFactory = Arc::new(move |t: &beacon_core::domain::Target| {
        if fail_next_for_factory.load(Ordering::SeqCst) {
            return Err(format!("cannot build client for {}", t.name));
        }
        let key = beacon_core::domain::TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn beacon_core::plugin::Metric> =
            Arc::new(beacon_core::testing::ScriptedMetric::new(vec![
                beacon_core::domain::Outcome::Up { status: 200 },
            ]));
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    });
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    // First reload succeeds: "api" (from BASE) starts running and is published.
    let held = state.writer.lock().await;
    let first = beacon_core::api::reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(first.added, vec!["api".to_string()]);
    assert_eq!(
        state.targets.read().await.len(),
        1,
        "the target must be published after starting"
    );

    // Second reload's build fails for every target.
    fail_next.store(true, Ordering::SeqCst);
    let held = state.writer.lock().await;
    let second = beacon_core::api::reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(
        second.failed.len(),
        1,
        "the failing reload must be reported"
    );

    let published = state.targets.read().await;
    assert_eq!(
        published.len(),
        1,
        "a target already running before a failing reload must stay published: {published:?}"
    );
    assert_eq!(published[0].name, "api");
}

#[tokio::test]
async fn a_corrupt_config_on_disk_is_a_server_error_not_a_bad_request() {
    // The client's request is well formed; the daemon's own config file is
    // not. Answering 400 would send the customer to debug the wrong thing.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, "not = = valid").unwrap(); // Malformed TOML

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path.clone(),
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    let (code, body) = post(
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state,
    )
    .await;

    assert_eq!(
        code, 500,
        "a corrupt config is a server-side problem: {body}"
    );
    assert!(
        !body.contains(&path.display().to_string()),
        "path leaked: {body}"
    );
}

/// CRITICAL 1: a PUT that changes only one field must not revert every other
/// tuning value to the daemon's defaults. Before the merge-with-existing fix
/// in `src/api/targets.rs::update`, `to_section` filled every omitted field
/// with `None`, and `upsert_target` fully replaced the `[[target]]` table --
/// so a operator who opened the edit form, changed only the URL, and saved
/// silently reset every threshold that was not part of the (still-incomplete)
/// form. This test asserts each of the nine optional fields individually so a
/// future regression names exactly which one broke, rather than a single
/// combined assertion masking which field regressed.
#[tokio::test]
async fn editing_one_field_preserves_every_other_setting() {
    const FULLY_TUNED: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name               = "api"
url                = "https://api.example.com/health"
interval           = "10s"
timeout            = "7s"
connect_timeout    = "3s"
degraded_above     = "500ms"
expect_status      = 204
failure_threshold  = 5
recovery_threshold = 4
degraded_threshold = 6
alert_cooldown     = "1h"
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, FULLY_TUNED).unwrap();
    let state = state_for(path.clone());

    // Only `url` changes; every other field is omitted from the request, the
    // same way the (pre-fix) edit form only ever sent `name` and `url`.
    let (code, body) = put(
        "/api/targets/api",
        r#"{"name":"api","url":"https://api.example.com/health2"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "edit should succeed: {body}");

    let on_disk = std::fs::read_to_string(&path).unwrap();
    let config = beacon_core::config::Config::load(&path).unwrap();
    let target = config.target.iter().find(|t| t.name == "api").unwrap();

    assert_eq!(
        target.url.as_deref(),
        Some("https://api.example.com/health2"),
        "url should have changed"
    );
    assert_eq!(
        target.interval,
        Some(std::time::Duration::from_secs(10)),
        "interval reverted: {on_disk}"
    );
    assert_eq!(
        target.timeout,
        Some(std::time::Duration::from_secs(7)),
        "timeout reverted: {on_disk}"
    );
    assert_eq!(
        target.connect_timeout,
        Some(std::time::Duration::from_secs(3)),
        "connect_timeout reverted: {on_disk}"
    );
    assert_eq!(
        target.degraded_above,
        Some(std::time::Duration::from_millis(500)),
        "degraded_above reverted: {on_disk}"
    );
    assert_eq!(
        target.expect_status,
        Some(204),
        "expect_status reverted: {on_disk}"
    );
    assert_eq!(
        target.failure_threshold,
        Some(5),
        "failure_threshold reverted: {on_disk}"
    );
    assert_eq!(
        target.recovery_threshold,
        Some(4),
        "recovery_threshold reverted: {on_disk}"
    );
    assert_eq!(
        target.degraded_threshold,
        Some(6),
        "degraded_threshold reverted: {on_disk}"
    );
    assert_eq!(
        target.alert_cooldown,
        Some(std::time::Duration::from_secs(3600)),
        "alert_cooldown reverted: {on_disk}"
    );
}

/// IMPORTANT: a PUT edit must not drop an operator's hand-written per-metric
/// `settings` block. Task 9 gave the GUI a real settings form
/// (ui/src/settings-form.ts, wired into ui/src/targets.ts), so a real edit
/// CAN now submit `settings` explicitly -- but this test covers the other
/// case, still common: an edit to only the scalar tuning fields (name, url,
/// thresholds, ...) that never touches the settings form at all, so its
/// request body omits `settings` entirely, exactly like
/// `editing_one_field_preserves_every_other_setting` above proves for the
/// nine scalar tuning fields. `settings` must survive that kind of edit the
/// same way those nine fields do. (For the case where `settings` IS
/// submitted but only partially -- one field of a multi-field metric --
/// see `editing_one_settings_field_preserves_the_others_in_the_same_metric_
/// block` below, which covers the per-key merge within a submitted plugin
/// block.) This is the API-level counterpart to the writer-level round-trip
/// test in `config_writes_are_atomic.rs`: that test proves the TOML
/// serialisation of a settings block is correct; this one proves the PUT
/// handler actually reaches it with the merged section rather than the
/// empty one `to_section` builds from a request body with no `settings` key.
#[tokio::test]
async fn editing_a_target_preserves_its_per_metric_settings() {
    const WITH_SETTINGS: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"

[target.settings.web-vitals.tls]
warn_days = 14

[target.settings.web-vitals.uptime]
expect_status = 200
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_SETTINGS).unwrap();
    let state = state_for(path.clone());

    // GUI-shaped request: only name and url, the same fields the edit form
    // sends today. No `settings` key at all.
    let (code, body) = put(
        "/api/targets/api",
        r#"{"name":"api","url":"https://api.example.com/health2"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "edit should succeed: {body}");

    let on_disk = std::fs::read_to_string(&path).unwrap();
    let config = beacon_core::config::Config::load(&path).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(
        errors.is_empty(),
        "written config should validate cleanly: {errors:?}"
    );
    let target = targets.iter().find(|t| t.name == "api").unwrap();

    assert_eq!(
        target.url().unwrap().as_str(),
        "https://api.example.com/health2",
        "url should have changed"
    );

    let tls = target
        .metric_settings("web-vitals", "tls")
        .unwrap_or_else(|| panic!("tls settings dropped by the edit: {on_disk}"));
    assert_eq!(
        tls.get("warn_days").and_then(|v| v.as_integer()),
        Some(14),
        "tls settings reverted: {on_disk}"
    );

    let uptime = target
        .metric_settings("web-vitals", "uptime")
        .unwrap_or_else(|| panic!("uptime settings dropped by the edit: {on_disk}"));
    assert_eq!(
        uptime.get("expect_status").and_then(|v| v.as_integer()),
        Some(200),
        "uptime settings reverted: {on_disk}"
    );
}

/// The schema-driven settings form (Task 9) submits one plugin's complete
/// settings block through `TargetInput::settings`. That submission must
/// (a) actually reach disk under the right `plugin_id`/`metric_id` keys and
/// (b) merge per-plugin, not all-or-nothing: a submission naming only
/// "web-vitals" must not wipe some OTHER plugin's hand-written settings
/// block that this request never mentioned.
#[tokio::test]
async fn submitted_settings_land_under_the_right_plugin_and_preserve_others() {
    const WITH_OTHER_PLUGIN_SETTINGS: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"

[target.settings.some-other-plugin.widget]
threshold = 99
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_OTHER_PLUGIN_SETTINGS).unwrap();
    let state = state_for(path.clone());

    let (code, body) = put(
        "/api/targets/api",
        r#"{
            "name": "api",
            "url": "https://api.example.com/health",
            "settings": {
                "web-vitals": {
                    "tls": {"warn_days": 21, "critical_days": 5, "interval": "2h"}
                }
            }
        }"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "settings edit should succeed: {body}");

    let config = beacon_core::config::Config::load(&path).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(
        errors.is_empty(),
        "written config should validate cleanly: {errors:?}"
    );
    let target = targets.iter().find(|t| t.name == "api").unwrap();

    let tls = target
        .metric_settings("web-vitals", "tls")
        .unwrap_or_else(|| panic!("submitted tls settings did not land"));
    assert_eq!(tls.get("warn_days").and_then(|v| v.as_integer()), Some(21));
    assert_eq!(
        tls.get("critical_days").and_then(|v| v.as_integer()),
        Some(5)
    );

    let other = target
        .metric_settings("some-other-plugin", "widget")
        .unwrap_or_else(|| panic!("unrelated plugin's settings were wiped by this edit"));
    assert_eq!(
        other.get("threshold").and_then(|v| v.as_integer()),
        Some(99),
        "unrelated plugin's settings must survive an edit that never mentioned it"
    );
}

/// CRITICAL (review round 1, finding 1): the settings form
/// (ui/src/settings-form.ts) omits a blank field from its submission
/// entirely, and its own on-screen note tells the operator "leaving a field
/// blank keeps it unchanged" (targets.ts). That promise is per-FIELD, not
/// per-plugin. The merge in `merge_with_existing` must honour it at the same
/// granularity: submitting only `warn_days` for `web-vitals.tls` must not
/// drop `critical_days`, `interval`, or a hand-written key the schema does
/// not even know about (`custom_note` here stands in for that).
///
/// This is the test the previous round's
/// `submitted_settings_land_under_the_right_plugin_and_preserve_others`
/// did NOT cover: that test's fixture has no PRE-EXISTING `web-vitals`
/// settings block at all, so `or_insert_with` on the plugin-id level was
/// never exercised against a plugin the submission also touches -- it only
/// proved cross-plugin preservation, not within-plugin, within-metric
/// preservation. This test starts from a target that already has a full
/// `web-vitals.tls` block and submits exactly one field for it.
#[tokio::test]
async fn editing_one_settings_field_preserves_the_others_in_the_same_metric_block() {
    const WITH_FULL_TLS_SETTINGS: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"

[target.settings.web-vitals.tls]
warn_days = 14
critical_days = 3
interval = "1h"
custom_note = "hand-written key the schema does not declare"
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_FULL_TLS_SETTINGS).unwrap();
    let state = state_for(path.clone());

    // Submit ONLY warn_days for web-vitals.tls -- exactly what the settings
    // form sends when the operator edits one field and leaves the rest
    // blank (blank fields are omitted by settings-form.ts's `collect`).
    let (code, body) = put(
        "/api/targets/api",
        r#"{
            "name": "api",
            "url": "https://api.example.com/health",
            "settings": {
                "web-vitals": {
                    "tls": {"warn_days": 21}
                }
            }
        }"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "settings edit should succeed: {body}");

    let config = beacon_core::config::Config::load(&path).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(
        errors.is_empty(),
        "written config should validate cleanly: {errors:?}"
    );
    let target = targets.iter().find(|t| t.name == "api").unwrap();

    let tls = target
        .metric_settings("web-vitals", "tls")
        .unwrap_or_else(|| {
            panic!(
                "tls settings dropped entirely by the edit: {on_disk}",
                on_disk = std::fs::read_to_string(&path).unwrap()
            )
        });

    assert_eq!(
        tls.get("warn_days").and_then(|v| v.as_integer()),
        Some(21),
        "the submitted field should have taken the new value"
    );
    assert_eq!(
        tls.get("critical_days").and_then(|v| v.as_integer()),
        Some(3),
        "critical_days must survive an edit that only touched warn_days"
    );
    assert_eq!(
        tls.get("interval").and_then(|v| v.as_str()),
        Some("1h"),
        "interval must survive an edit that only touched warn_days"
    );
    assert_eq!(
        tls.get("custom_note").and_then(|v| v.as_str()),
        Some("hand-written key the schema does not declare"),
        "a hand-written key the schema does not know about must survive too"
    );
}

/// IMPORTANT: one hand-broken target elsewhere in the file must not block a
/// write to a different, valid target. `Config::into_targets` (used both by
/// startup and by `validate_with`) reports errors for every `[[target]]`, but
/// startup tolerates exactly this config -- it skips the broken target with a
/// warning and runs the rest -- so a write that is scoped to the target being
/// changed must succeed here too.
#[tokio::test]
async fn a_broken_target_elsewhere_does_not_block_writes_to_others() {
    const ONE_BROKEN: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "good"
url  = "https://good.example.com/health"

[[target]]
name = "broken"
url  = "not a url at all"
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, ONE_BROKEN).unwrap();

    // Adding a third, unrelated target must succeed.
    let (code, body) = post(
        "/api/targets",
        r#"{"name":"third","url":"https://third.example.com/health"}"#,
        state_for(path.clone()),
    )
    .await;
    assert_eq!(
        code, 200,
        "adding a new target must not be blocked by an unrelated broken one: {body}"
    );

    // Editing the valid pre-existing target must also succeed.
    let (code, body) = put(
        "/api/targets/good",
        r#"{"name":"good","url":"https://good.example.com/health2"}"#,
        state_for(path),
    )
    .await;
    assert_eq!(
        code, 200,
        "editing a valid target must not be blocked by an unrelated broken one: {body}"
    );
}

#[tokio::test]
async fn a_configured_target_that_cannot_be_built_is_listed_after_a_reload() {
    // A target whose build fails is listed on a reload as on a restart,
    // where `/api/status` reports it as not running, rather than left out
    // until the next restart lists it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(
        &path,
        format!("{BASE}\n[[target]]\nname = \"bad\"\nurl = \"https://bad.example.com/\"\n"),
    )
    .unwrap();

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory = Arc::new(|t: &beacon_core::domain::Target| {
        if t.name == "bad" {
            return Err(format!(
                "could not prepare p/m for target {}: bad setting",
                t.name
            ));
        }
        let key = beacon_core::domain::TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn beacon_core::plugin::Metric> =
            Arc::new(beacon_core::testing::ScriptedMetric::new(vec![
                beacon_core::domain::Outcome::Up { status: 200 },
            ]));
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    });
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    let held = state.writer.lock().await;
    let report = beacon_core::api::reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(report.failed.len(), 1, "{report:?}");

    let names: Vec<String> = state
        .targets
        .read()
        .await
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert_eq!(names, vec!["api".to_string(), "bad".to_string()]);
}
