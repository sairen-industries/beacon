//! An edit through the API reaches the target the supervisor was reloaded
//! with: an omitted URL keeps the configured one, credentials and query
//! intact, and a setting sent as `null` is gone.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;
use http_body_util::BodyExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn put(path: &str, body: &str, state: AppState) -> (u16, String) {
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

#[tokio::test]
async fn an_edit_keeps_the_url_and_clears_a_setting_on_the_reloaded_target() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let port = server.url("/").port().unwrap();
    let url = format!("http://user:pass@127.0.0.1:{port}/?key=abc");

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("beacon.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "api"
url = "{url}"

[target.settings.web-vitals.tls]
warn_days = 20
"#,
            db = dir.path().join("t.db").display(),
        ),
    )
    .unwrap();

    let (targets, errors) = Config::load(&config_path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);
    assert!(targets[0].settings.contains_key("web-vitals"));

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
    let supervisor = Arc::new(build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    ));
    assert!(supervisor.apply(targets.clone()).await.failed.is_empty());

    let state = AppState {
        store,
        targets: Arc::new(RwLock::new(targets)),
        token: None,
        writer: Arc::new(ConfigWriter::new(config_path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: config_path.clone(),
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    let (code, body) = put(
        "/api/targets/api",
        r#"{"name":"api","timeout":"9s","settings":{"web-vitals":{"tls":{"warn_days":null}}}}"#,
        state.clone(),
    )
    .await;
    supervisor.shutdown().await;
    assert_eq!(code, 200, "{body}");

    // What the supervisor was reloaded with.
    let running = state.targets.read().await.clone();
    assert_eq!(running.len(), 1);
    assert_eq!(
        running[0].url().unwrap().as_str(),
        url,
        "omitted url was not kept"
    );
    assert_eq!(running[0].timeout, Duration::from_secs(9));
    assert!(
        !running[0].settings.contains_key("web-vitals"),
        "cleared setting still present: {:?}",
        running[0].settings
    );

    // And the file on disk agrees.
    let on_disk = Config::load(&config_path).unwrap();
    assert_eq!(on_disk.target.len(), 1);
    let section = &on_disk.target[0];
    assert_eq!(section.url.as_deref(), Some(url.as_str()));
    assert_eq!(section.timeout, Some(Duration::from_secs(9)));
    assert!(
        !section.settings.contains_key("web-vitals"),
        "cleared setting still on disk: {:?}",
        section.settings
    );
}
