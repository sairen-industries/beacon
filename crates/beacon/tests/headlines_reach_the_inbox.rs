//! A web-vitals metric's own headline reaches an inbox through the production
//! wiring: `[notifier.email]` in a parsed config, `notify::build`, the
//! supervisor, and the email subject.
//!
//! Rationale (rows 5.1, 5.3): per-task tests prove each side alone — the
//! email notifier sends whatever event it is handed, `text::subject` carries
//! the headline, and `notify::build` returns an email notifier for a valid
//! section. The links no per-task test crosses are `notify::build` turning
//! the operator's `[notifier.email]` into a notifier the running supervisor
//! actually uses, and the subject carrying the registered metric's own
//! headline. If either breaks, email is configured but silent, or every
//! subject falls back to core's generic headline.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::notify;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeSmtp};
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use tokio_util::sync::CancellationToken;

/// A loopback port nothing listens on: bound, read, then released.
async fn closed_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

/// `raw` with every folded header line joined back onto the line it
/// continues (RFC 5322 §2.2.3: a CRLF followed by whitespace is a fold).
/// lettre encodes only non-ASCII, which this subject is not, so unfolding is
/// the only decoding the match needs.
fn unfold(raw: &str) -> String {
    let normalised = raw.replace("\r\n", "\n");
    let mut out = String::with_capacity(normalised.len());
    for line in normalised.split('\n') {
        if line.starts_with([' ', '\t']) && !out.is_empty() {
            out.push(' ');
            out.push_str(line.trim_start());
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    out
}

#[tokio::test]
async fn an_uptime_outage_reaches_the_inbox_with_its_own_headline() {
    let smtp = FakeSmtp::start().await;
    let config: Config = toml::from_str(&format!(
        r#"
[notifier.email]
host = "127.0.0.1"
port = {port}
security = "none"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
        port = smtp.port()
    ))
    .unwrap();
    let (notifiers, warnings) = notify::build(&config.notifier);
    assert!(warnings.is_empty(), "{warnings:?}");

    let port = closed_port().await;
    let subject = format!(
        "Subject: [BEACON] DOWN api: api (127.0.0.1:{port}) is not responding: connection refused"
    );
    let mut target = sample_target();
    target.address =
        beacon_core::domain::Address::Url(format!("http://127.0.0.1:{port}/").parse().unwrap());
    target.failure_threshold = 2;
    target.interval = Duration::from_millis(200);
    let uptime = toml::Value::try_from(BTreeMap::from([(
        "interval".to_string(),
        "200ms".to_string(),
    )]))
    .unwrap();
    target.settings.insert(
        "web-vitals".to_string(),
        BTreeMap::from([("uptime".to_string(), uptime)]),
    );

    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("e2e.db")).unwrap());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), chrono::Utc::now())),
            proxmox: None,
        },
    )
    .unwrap();
    let supervisor = build_supervisor(store, notifiers, plugins, CancellationToken::new());
    assert!(supervisor.apply(vec![target]).await.failed.is_empty());

    let mut found = false;
    for _ in 0..200 {
        found = smtp
            .messages()
            .iter()
            .any(|m| unfold(m).lines().any(|l| l == subject));
        if found {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = supervisor.apply(vec![]).await;

    assert!(
        found,
        "timed out waiting for `{subject}`; received: {:#?}",
        smtp.messages()
    );
}
