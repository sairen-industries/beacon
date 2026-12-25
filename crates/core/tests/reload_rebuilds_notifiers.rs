//! A config reload rebuilds the notifiers alerting uses, so a channel added,
//! changed or removed in `beacon.toml` takes effect without a restart. A
//! section that cannot be built is skipped with a warning naming it, and never
//! takes the other channels down with it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use beacon_core::api::{reload, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{EmailSection, NotifierSection, Security, WebhookSection};
use beacon_core::notify;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{FakeSmtp, FakeStore};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

/// An `AppState` over a temp config file holding `contents`, with no
/// notifiers yet. The `TempDir` keeps the file alive for the test.
fn state_with_config(contents: &str) -> (AppState, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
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
    (state, path, dir)
}

fn names(state: &AppState) -> Vec<String> {
    state
        .supervisor
        .notifiers()
        .snapshot()
        .iter()
        .map(|n| n.name().to_string())
        .collect()
}

fn email(to: &str) -> EmailSection {
    EmailSection {
        host: "127.0.0.1".into(),
        port: Some(2525),
        security: Security::Plaintext,
        username: None,
        password: None,
        from: "beacon@example.com".into(),
        to: vec![to.into()],
        follow_ups: false,
    }
}

#[tokio::test]
async fn reload_picks_up_an_added_email_and_a_removed_webhook() {
    let smtp = FakeSmtp::start().await;
    let (state, path, _dir) = state_with_config(&format!(
        "{BASE}\n[[notifier.webhook]]\nurl = \"http://127.0.0.1:9/hook\"\n"
    ));
    let held = state.writer.lock().await;
    reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(names(&state), vec!["webhook"]);

    std::fs::write(
        &path,
        format!(
            "{BASE}\n[notifier.email]\nhost = \"127.0.0.1\"\nport = {}\nsecurity = \"none\"\nfrom = \"beacon@example.com\"\nto = [\"oncall@example.com\"]\n",
            smtp.port()
        ),
    )
    .unwrap();
    let held = state.writer.lock().await;
    reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(names(&state), vec!["email"]);
}

#[tokio::test]
async fn an_invalid_email_section_is_skipped_and_the_webhook_kept() {
    let (state, _path, _dir) = state_with_config(&format!(
        "{BASE}\n[[notifier.webhook]]\nurl = \"http://127.0.0.1:9/hook\"\n\n[notifier.email]\nhost = \"127.0.0.1\"\nsecurity = \"none\"\nfrom = \"beacon@example.com\"\nto = [\"not an address\"]\n"
    ));
    let held = state.writer.lock().await;
    reload(&state, &held).await.unwrap();
    drop(held);
    assert_eq!(names(&state), vec!["webhook"]);
}

#[test]
fn build_orders_webhooks_before_email() {
    let section = NotifierSection {
        webhook: vec![WebhookSection {
            url: "http://127.0.0.1:9/hook".into(),
            follow_ups: false,
        }],
        email: Some(email("oncall@example.com")),
    };
    let (built, warnings) = notify::build(&section);
    let names: Vec<&str> = built.iter().map(|n| n.name()).collect();
    assert_eq!(names, vec!["webhook", "email"]);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
}

/// Task 8 carry: the warning for a skipped email section names the section
/// and gives `EmailSection::validate`'s own reason, never the transport
/// wording `EmailNotifier::new` wraps a refusal in.
#[test]
fn a_skipped_email_section_is_warned_by_name_and_reason() {
    let section = NotifierSection {
        webhook: vec![],
        email: Some(email("not an address")),
    };
    let (built, warnings) = notify::build(&section);
    assert!(built.is_empty());
    assert_eq!(
        warnings.len(),
        1,
        "one warning per skipped section: {warnings:?}"
    );
    assert!(warnings[0].contains("[notifier.email]"), "{}", warnings[0]);
    assert!(
        warnings[0].contains("'not an address' is not a valid mailbox"),
        "{}",
        warnings[0]
    );
    assert!(!warnings[0].contains("could not reach"), "{}", warnings[0]);
}

/// A webhook whose URL does not parse is skipped with a warning naming its
/// section, and the valid one beside it is still built. The warning never
/// repeats the URL: webhook URLs are write-only and may carry a token.
#[test]
fn a_bad_webhook_url_is_skipped_and_named() {
    let section = NotifierSection {
        webhook: vec![
            WebhookSection {
                url: "not a url".into(),
                follow_ups: false,
            },
            WebhookSection {
                url: "http://127.0.0.1:9/hook".into(),
                follow_ups: false,
            },
        ],
        email: None,
    };
    let (built, warnings) = notify::build(&section);
    let names: Vec<&str> = built.iter().map(|n| n.name()).collect();
    assert_eq!(names, vec!["webhook"]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("[[notifier.webhook]]"),
        "{}",
        warnings[0]
    );
    assert!(!warnings[0].contains("not a url"), "{}", warnings[0]);
}
