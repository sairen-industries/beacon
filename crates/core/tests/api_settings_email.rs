//! Email is configured through `/api/settings` as well as `beacon.toml`.
//! The SMTP password is write-only: `GET` says whether one is in effect,
//! never what it is, and a blank password on `PUT` keeps the stored one.
//! `null` removes the section, an absent field leaves it alone, and an
//! invalid section is refused before anything is written.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// The environment variable that overrides the file's SMTP password.
const PASSWORD_VAR: &str = "BEACON__NOTIFIER__EMAIL__PASSWORD";

/// Every test in this binary holds this lock, so the one test that sets
/// `PASSWORD_VAR` is never observed by another. A tokio mutex, because the
/// guard is held across `.await`.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

const EMAIL_WITH_PASSWORD: &str = r#"
[notifier.email]
host = "smtp.example.com"
port = 2525
security = "starttls"
username = "beacon"
password = "s3cret"
from = "beacon@example.com"
to = ["oncall@example.com", "ops@example.com"]
"#;

const EMAIL_WITHOUT_PASSWORD: &str = r#"
[notifier.email]
host = "smtp.example.com"
security = "starttls"
username = "beacon"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#;

/// The seven defaults every settings `PUT` carries, with `extra` (a JSON
/// fragment starting with a comma, or empty) appended.
fn body(extra: &str) -> String {
    format!(
        r#"{{
            "interval": "30s",
            "timeout": "10s",
            "connect_timeout": "5s",
            "failure_threshold": 3,
            "recovery_threshold": 2,
            "degraded_threshold": 2,
            "alert_cooldown": "15m"{extra}
        }}"#
    )
}

/// A temp config file holding `contents`. The `TempDir` keeps it alive.
fn config_file(contents: &str) -> (PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (path, dir)
}

fn state_for(path: &Path) -> AppState {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.to_path_buf())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path.to_path_buf(),
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

async fn put(body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri("/api/settings")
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

async fn get(state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// `GET /api/settings`'s `email` field, as parsed JSON.
async fn get_email(path: &Path) -> serde_json::Value {
    let (code, body) = get(state_for(path)).await;
    assert_eq!(code, 200, "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    json.get("email")
        .cloned()
        .unwrap_or_else(|| panic!("no `email` field in: {body}"))
}

/// The `password` key of `[notifier.email]` as the file holds it.
fn file_password(path: &Path) -> Option<String> {
    Config::load(path)
        .unwrap()
        .notifier
        .email
        .and_then(|e| e.password)
}

/// Removes `PASSWORD_VAR` when dropped, so a failing assertion cannot leave
/// it set for the next test.
struct EnvVarGuard;

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        std::env::remove_var(PASSWORD_VAR);
    }
}

#[tokio::test]
async fn get_shows_email_but_never_the_password() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));

    let (code, body) = get(state_for(&path)).await;
    assert_eq!(code, 200, "{body}");
    assert!(!body.contains("s3cret"), "password leaked: {body}");

    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let email = &json["email"];
    assert_eq!(email["host"], "smtp.example.com", "{body}");
    assert_eq!(email["port"], 2525, "{body}");
    assert_eq!(email["security"], "starttls", "{body}");
    assert_eq!(email["username"], "beacon", "{body}");
    assert_eq!(email["from"], "beacon@example.com", "{body}");
    assert_eq!(
        email["to"],
        serde_json::json!(["oncall@example.com", "ops@example.com"]),
        "{body}"
    );
    assert_eq!(email["password_set"], true, "{body}");
    assert!(
        email.get("password").is_none(),
        "the view has no password field at all: {body}"
    );
}

#[tokio::test]
async fn put_replaces_email_and_reload_applies_it() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(BASE);
    let state = state_for(&path);

    let (code, resp) = put(
        &body(
            r#",
            "email": {
                "host": "127.0.0.1",
                "port": 2525,
                "security": "none",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{resp}");

    let email = Config::load(&path)
        .unwrap()
        .notifier
        .email
        .expect("[notifier.email] written");
    assert_eq!(email.host, "127.0.0.1");
    assert_eq!(email.port, Some(2525));
    assert_eq!(email.from, "beacon@example.com");
    assert_eq!(email.to, vec!["oncall@example.com".to_string()]);

    let names: Vec<String> = state
        .supervisor
        .notifiers()
        .snapshot()
        .iter()
        .map(|n| n.name().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["email"],
        "the reload must build the email notifier"
    );
}

#[tokio::test]
async fn a_blank_password_keeps_the_stored_one() {
    let _lock = LOCK.lock().await;

    // A stored password survives a save whose password is blank, while the
    // rest of the section is replaced.
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));
    let (code, resp) = put(
        &body(
            r#",
            "email": {
                "host": "mail.example.net",
                "security": "starttls",
                "username": "beacon",
                "password": "",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        state_for(&path),
    )
    .await;
    assert_eq!(code, 200, "{resp}");
    let email = Config::load(&path).unwrap().notifier.email.unwrap();
    assert_eq!(email.host, "mail.example.net", "the save replaced the host");
    assert_eq!(
        email.password.as_deref(),
        Some("s3cret"),
        "a blank password keeps the stored one"
    );

    // A file with no password stays without one: absent stays absent.
    let (path, _dir2) = config_file(&format!("{BASE}{EMAIL_WITHOUT_PASSWORD}"));
    let (code, resp) = put(
        &body(
            r#",
            "email": {
                "host": "mail.example.net",
                "security": "starttls",
                "username": "beacon",
                "password": "",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        state_for(&path),
    )
    .await;
    assert_eq!(code, 200, "{resp}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("mail.example.net"),
        "the save replaced the host: {text}"
    );
    assert!(
        !text.contains("password"),
        "a blank password must not write a password key: {text}"
    );
    assert_eq!(file_password(&path), None);
    assert_eq!(get_email(&path).await["password_set"], false);
}

#[tokio::test]
async fn the_env_password_counts_as_set() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITHOUT_PASSWORD}"));

    std::env::set_var(PASSWORD_VAR, "from-the-environment");
    let _guard = EnvVarGuard;

    let (code, body) = get(state_for(&path)).await;
    assert_eq!(code, 200, "{body}");
    assert!(
        !body.contains("from-the-environment"),
        "env password leaked: {body}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        json["email"]["password_set"], true,
        "a password from the environment is in effect: {body}"
    );
    assert_eq!(file_password(&path), None, "the file has no password");
}

#[tokio::test]
async fn null_removes_email() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));

    let (code, resp) = put(&body(r#", "email": null"#), state_for(&path)).await;
    assert_eq!(code, 200, "{resp}");

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        Config::load(&path).unwrap().notifier.email.is_none(),
        "[notifier.email] must be gone: {text}"
    );
    assert!(
        !text.contains("s3cret"),
        "the password went with it: {text}"
    );
    assert!(get_email(&path).await.is_null());
}

#[tokio::test]
async fn absent_email_leaves_it_unchanged() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));

    let (code, resp) = put(&body(""), state_for(&path)).await;
    assert_eq!(code, 200, "{resp}");

    let email = Config::load(&path).unwrap().notifier.email.unwrap();
    assert_eq!(email.host, "smtp.example.com");
    assert_eq!(email.port, Some(2525));
    assert_eq!(email.password.as_deref(), Some("s3cret"));
    assert_eq!(
        email.to,
        vec![
            "oncall@example.com".to_string(),
            "ops@example.com".to_string()
        ]
    );

    let view = get_email(&path).await;
    assert_eq!(view["host"], "smtp.example.com", "{view}");
    assert_eq!(view["password_set"], true, "{view}");
}

#[tokio::test]
async fn an_invalid_email_is_refused_before_writing() {
    let _lock = LOCK.lock().await;
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));
    let before = std::fs::read(&path).unwrap();

    let (code, resp) = put(
        &body(
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "starttls",
                "from": "beacon@example.com",
                "to": []
            }"#,
        ),
        state_for(&path),
    )
    .await;
    assert_eq!(code, 400, "an empty `to` is refused: {resp}");
    assert!(resp.contains("email"), "the error names email: {resp}");
    assert!(!resp.contains("s3cret"), "password leaked: {resp}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "nothing is written when the email section is invalid"
    );
}

#[tokio::test]
async fn a_password_kept_from_the_file_still_needs_a_username() {
    let _lock = LOCK.lock().await;

    // A blank password keeps the file's one, so the section as it will
    // stand after the save has a password: dropping the username is a
    // save the runtime would refuse, and so is `security = "none"`.
    for (case, email) in [
        (
            "no username",
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "starttls",
                "password": "",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        (
            "security none",
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "none",
                "password": "",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
    ] {
        let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_PASSWORD}"));
        let before = std::fs::read(&path).unwrap();

        let (code, resp) = put(&body(email), state_for(&path)).await;
        assert_eq!(
            code, 400,
            "{case}: the kept file password makes the section invalid: {resp}"
        );
        assert!(!resp.contains("s3cret"), "{case}: password leaked: {resp}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "{case}: nothing is written when the section is refused"
        );
    }
}

#[tokio::test]
async fn the_env_password_counts_when_validating_a_save() {
    let _lock = LOCK.lock().await;

    // The file has a username and no password; the password comes from the
    // environment, which overrides the file once the section exists. A save
    // the runtime would refuse must be a 400, not a 200 that silently stops
    // email alerting.
    std::env::set_var(PASSWORD_VAR, "from-the-environment");
    let _guard = EnvVarGuard;

    for (case, email) in [
        (
            "security none",
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "none",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        (
            "no username",
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "starttls",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
    ] {
        let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITHOUT_PASSWORD}"));
        let before = std::fs::read(&path).unwrap();

        let (code, resp) = put(&body(email), state_for(&path)).await;
        assert_eq!(
            code, 400,
            "{case}: the environment's password makes the section invalid: {resp}"
        );
        assert!(
            !resp.contains("from-the-environment"),
            "{case}: env password leaked: {resp}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "{case}: nothing is written when the section is refused"
        );
    }

    // Positive control: with a username the same save is valid, and the
    // reload builds the email notifier with the environment's password.
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITHOUT_PASSWORD}"));
    let state = state_for(&path);
    let (code, resp) = put(
        &body(
            r#",
            "email": {
                "host": "smtp.example.com",
                "security": "starttls",
                "username": "beacon",
                "from": "beacon@example.com",
                "to": ["oncall@example.com"]
            }"#,
        ),
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{resp}");
    let names: Vec<String> = state
        .supervisor
        .notifiers()
        .snapshot()
        .iter()
        .map(|n| n.name().to_string())
        .collect();
    assert_eq!(names, vec!["email"], "the reload builds the email notifier");
    assert_eq!(
        file_password(&path),
        None,
        "the env password is not written"
    );
}
