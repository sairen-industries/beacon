//! Through the real wiring: a save the plugins cannot build is refused with
//! a 400 before `beacon.toml` is written, the running target keeps being
//! probed, and the dry run leaves no cache entry behind.
//!
//! Rationale: the pre-check asks the production `MetricFactory`, whose
//! `uptime` caches a client per target id in `prepare`. A dry run under the
//! real id would replace or drop the running target's client, so this
//! pins that the real entry stays and no dry-run entry is left. A
//! heartbeat target is judged by the same factory, so its plugin's refusal
//! is a 400 too.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, AppState};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::domain::TargetId;
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::supervisor::Supervisor;
use beacon_core::testing::FakeStore;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;
use http_body_util::BodyExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Polls `done` every 20 ms for up to 5 s.
async fn poll(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

async fn send(method: &str, path: &str, body: &str, state: AppState) -> (u16, String) {
    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method(method)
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

struct Rig {
    server: TestServer,
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    store: Arc<FakeStore>,
    plugin: Arc<WebVitalsPlugin>,
    supervisor: Arc<Supervisor>,
    state: AppState,
}

/// `api` on a loopback site, its uptime every 200 ms, running.
async fn rig() -> Rig {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(
        &path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "api"
url = "{url}"

[target.settings.web-vitals.uptime]
interval = "200ms"
"#,
            db = dir.path().join("t.db").display(),
            url = server.url("/"),
        ),
    )
    .unwrap();

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    let store = Arc::new(FakeStore::new());
    let plugin = Arc::new(WebVitalsPlugin::new());
    let plugins: Vec<Arc<dyn Plugin>> = vec![plugin.clone() as Arc<dyn Plugin>];
    let supervisor = Arc::new(build_supervisor(
        store.clone() as Arc<dyn Store>,
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    ));
    assert!(supervisor.apply(targets.clone()).await.failed.is_empty());

    let state = AppState {
        store: store.clone() as Arc<dyn Store>,
        targets: Arc::new(RwLock::new(targets)),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: path.clone(),
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };
    Rig {
        server,
        _dir: dir,
        path,
        store,
        plugin,
        supervisor,
        state,
    }
}

fn uptime_rows(store: &FakeStore) -> usize {
    store
        .recorded()
        .iter()
        .filter(|r| r.key.metric == "uptime")
        .count()
}

#[tokio::test]
async fn the_real_plugins_refuse_an_edit_and_the_target_keeps_running() {
    let rig = rig().await;
    assert!(poll(|| uptime_rows(&rig.store) >= 1).await, "never probed");
    let before = std::fs::read(&rig.path).unwrap();

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","settings":{"web-vitals":{"headers":{"required":"no-such-check"}}}}"#,
        rig.state.clone(),
    )
    .await;

    assert_eq!(code, 400, "{body}");
    assert!(
        body.contains("unknown header check \"no-such-check\""),
        "{body}"
    );
    assert_eq!(
        std::fs::read(&rig.path).unwrap(),
        before,
        "a refused edit must leave the file as it was"
    );
    assert_eq!(
        rig.plugin.cached_targets_for_test(),
        vec![TargetId("api".into())],
        "the running target's cache entry must stay, and no dry-run entry may be left"
    );
    let rows = uptime_rows(&rig.store);
    assert!(
        poll(|| uptime_rows(&rig.store) >= rows + 2).await,
        "the running target stopped being probed after a refused edit"
    );
    rig.supervisor.shutdown().await;
}

#[tokio::test]
async fn the_real_plugins_refuse_an_add_and_leave_no_cache() {
    let rig = rig().await;
    assert!(poll(|| uptime_rows(&rig.store) >= 1).await, "never probed");
    let before = std::fs::read(&rig.path).unwrap();

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/","settings":{"web-vitals":{"headers":{"required":"no-such-check"}}}}"#,
        rig.state.clone(),
    )
    .await;

    assert_eq!(code, 400, "{body}");
    assert!(
        body.contains("unknown header check \"no-such-check\""),
        "{body}"
    );
    assert_eq!(
        std::fs::read(&rig.path).unwrap(),
        before,
        "a refused add must leave the file as it was"
    );
    assert_eq!(
        rig.plugin.cached_targets_for_test(),
        vec![TargetId("api".into())],
        "a refused add left a cache entry behind"
    );
    rig.supervisor.shutdown().await;
}

/// An accepted save is checked too, and its dry run cleans up after
/// itself: the factory forgets on its own only when a build fails, so on
/// success `check_build` must forget the scratch id, or every accepted
/// save would leave a cached client behind under it.
#[tokio::test]
async fn an_accepted_save_leaves_no_dry_run_entry_behind() {
    let rig = rig().await;
    assert!(poll(|| uptime_rows(&rig.store) >= 1).await, "never probed");

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","timeout":"9s"}"#,
        rig.state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        rig.plugin.cached_targets_for_test(),
        vec![TargetId("api".into())],
        "an accepted edit must leave only the running target's entry"
    );

    let (code, body) = send(
        "POST",
        "/api/targets",
        &format!(r#"{{"name":"web","url":"{}"}}"#, rig.server.url("/web")),
        rig.state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        rig.plugin.cached_targets_for_test(),
        vec![TargetId("api".into()), TargetId("web".into())],
        "an accepted add must leave only the running targets' entries"
    );
    rig.supervisor.shutdown().await;
}

/// A heartbeat target's settings are judged by its plugin's `prepare` like
/// any other target's: a zero `period` (every check-in late at once) is
/// refused before the file is written, on an edit and on an add.
#[tokio::test]
async fn the_real_heartbeat_plugin_refuses_a_zero_period() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(
        &path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "nightly"
heartbeat = "traceHeartbeatToken_0123456789"

[target.settings.heartbeat.checkin]
interval = "200ms"
"#,
            db = dir.path().join("t.db").display(),
        ),
    )
    .unwrap();

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    let store = Arc::new(FakeStore::new());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(
                store.clone() as Arc<dyn Store>,
                chrono::Utc::now(),
            )),
            proxmox: None,
        },
    )
    .unwrap();
    let supervisor = Arc::new(build_supervisor(
        store.clone() as Arc<dyn Store>,
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    ));
    let report = supervisor.apply(targets.clone()).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let state = AppState {
        store: store.clone() as Arc<dyn Store>,
        targets: Arc::new(RwLock::new(targets)),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: path.clone(),
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };
    let before = std::fs::read(&path).unwrap();

    let (code, body) = send(
        "PUT",
        "/api/targets/nightly",
        r#"{"name":"nightly","settings":{"heartbeat":{"checkin":{"period":"0s"}}}}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("period must be more than zero"), "{body}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused heartbeat edit must leave the file as it was"
    );

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"weekly","heartbeat":true,"settings":{"heartbeat":{"checkin":{"period":"0s"}}}}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("period must be more than zero"), "{body}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused heartbeat add must leave the file as it was"
    );
    supervisor.shutdown().await;
}
