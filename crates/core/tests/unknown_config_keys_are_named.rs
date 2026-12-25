//! A key in beacon.toml that BEACON does not read is named, with its table.
//!
//! Rationale: most tables ignore a key they do not name, so a typo such as
//! `[defaults] remind_evry = "4h"` loaded without a word and no reminder was
//! ever sent. `Config::load` now lists such keys on `Config::unknown_keys`
//! (the daemon logs them); it never refuses one, so a typo cannot stop
//! BEACON starting or a dashboard save. Tables whose keys a plugin or an
//! evidence source owns are left to their owners' own checks.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use beacon_core::config::writer::{ConfigWriter, DefaultsWrite, EmailWrite, WebhookWrite};
use beacon_core::config::{
    Config, EmailSection, ScopeSection, Security, TargetSection, UnknownKey,
};

/// A valid config holding one misspelt or unread key in each checked table.
const MISTAKES: &str = r#"
[[targets]]
name = "plural"

[store]
retension = "30d"

[defaults]
remind_evry = "4h"

[[target]]
name = "shop"
url = "https://shop.example.com/"
remind_evry = "4h"
owner = "web-team"

[[target]]
name = "blog"
url = "https://blog.example.com/"
alert_cooldwn = "5m"

[notifier]
webhoook = []

[[notifier.webhook]]
url = "https://hooks.example.com/beacon"
followups = true

[notifier.email]
host = "smtp.example.com"
from = "beacon@example.com"
to = ["oncall@example.com"]
pasword = "hunter2"
"#;

fn load(text: &str) -> Config {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, text).unwrap();
    Config::load(&path).unwrap()
}

fn key(table: &str, key: &str) -> UnknownKey {
    UnknownKey {
        table: table.into(),
        key: key.into(),
    }
}

#[test]
fn a_misspelt_key_in_each_table_is_named() {
    assert_eq!(
        load(MISTAKES).unknown_keys,
        vec![
            key("the top level", "targets"),
            key("[store]", "retension"),
            key("[defaults]", "remind_evry"),
            key("[[target]] \"shop\"", "owner"),
            key("[[target]] \"shop\"", "remind_evry"),
            key("[[target]] \"blog\"", "alert_cooldwn"),
            key("[notifier]", "webhoook"),
            key("[[notifier.webhook]] #1", "followups"),
            key("[notifier.email]", "pasword"),
        ]
    );
}

#[test]
fn the_line_names_the_table_and_the_key() {
    assert_eq!(
        key("[defaults]", "remind_evry").line(),
        "beacon.toml: [defaults] has an unknown key \"remind_evry\"; BEACON does not read it, \
         so it has no effect (check the spelling)"
    );
}

/// Control: an unknown key is named, never refused.
#[test]
fn an_unknown_key_never_fails_the_load() {
    let (targets, errors) = load(MISTAKES).into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    let names: Vec<_> = targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["shop", "blog"]);
}

/// Control: a settings block belongs to its plugin and an evidence table to
/// its source; each checks its own keys.
#[test]
fn plugin_and_source_tables_are_left_to_their_owners() {
    let config = load(
        r#"
[[target]]
name = "shop"
url = "https://shop.example.com/"

[target.settings.some-plugin.some-metric]
anything = 1

[evidence.some-source]
whatever = "x"
"#,
    );
    assert_eq!(config.unknown_keys, vec![]);
}

#[test]
fn inline_tables_are_checked_like_sections() {
    let config = load(
        r#"
defaults = { remind_evry = "4h" }

[[target]]
name = "shop"
url = "https://shop.example.com/"
"#,
    );
    assert_eq!(config.unknown_keys, vec![key("[defaults]", "remind_evry")]);
}

/// Control: the example every operator starts from warns about nothing.
#[test]
fn the_example_config_has_no_unknown_key() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../beacon.example.toml");
    let config = Config::load(&example).unwrap();
    assert_eq!(config.unknown_keys, vec![]);
}

fn every_field(name: &str) -> TargetSection {
    let mut settings = BTreeMap::new();
    let mut metrics = BTreeMap::new();
    let mut raw = toml::Table::new();
    raw.insert("some_setting".into(), toml::Value::Integer(1));
    metrics.insert("some-metric".to_string(), toml::Value::Table(raw));
    settings.insert("some-plugin".to_string(), metrics);
    TargetSection {
        name: name.into(),
        url: Some("https://shop.example.com/".into()),
        host: Some("shop.example.com".into()),
        port: Some(443),
        heartbeat: Some("0123456789abcdef0123456789abcdef".into()),
        interval: Some(Duration::from_secs(60)),
        timeout: Some(Duration::from_secs(9)),
        connect_timeout: Some(Duration::from_secs(4)),
        degraded_above: Some(Duration::from_secs(2)),
        expect_status: Some(204),
        failure_threshold: Some(4),
        recovery_threshold: Some(3),
        degraded_threshold: Some(5),
        alert_cooldown: Some(Duration::from_secs(600)),
        remind_every: Some(Duration::from_secs(3600)),
        settings,
        scope: Some(ScopeSection {
            guest: Some("pve1/ct/101".into()),
            node: None,
            exporter: Some("box".into()),
            units: vec!["nginx.service".into()],
            containers: vec!["shop".into()],
        }),
    }
}

fn address_only(name: &str) -> TargetSection {
    let mut section = every_field(name);
    section.url = None;
    section.host = None;
    section.port = None;
    section.heartbeat = None;
    section.interval = None;
    section.timeout = None;
    section.connect_timeout = None;
    section.degraded_above = None;
    section.expect_status = None;
    section.failure_threshold = None;
    section.recovery_threshold = None;
    section.degraded_threshold = None;
    section.alert_cooldown = None;
    section.remind_every = None;
    section.settings = BTreeMap::new();
    section.scope = None;
    section
}

#[test]
fn nothing_the_dashboard_writes_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, "[store]\npath = \"/var/lib/beacon/beacon.db\"\n").unwrap();
    let writer = ConfigWriter::new(path.clone());

    writer
        .upsert_target(writer.mtime().unwrap(), &every_field("shop"))
        .unwrap();
    let mut host = address_only("box");
    host.host = Some("box.example.com".into());
    host.port = Some(9100);
    writer
        .upsert_target(writer.mtime().unwrap(), &host)
        .unwrap();
    let mut heartbeat = address_only("backup");
    heartbeat.heartbeat = Some("fedcba9876543210fedcba9876543210".into());
    writer
        .upsert_target(writer.mtime().unwrap(), &heartbeat)
        .unwrap();
    writer
        .rename_target(writer.mtime().unwrap(), "shop", &every_field("store"))
        .unwrap();
    writer
        .upsert_settings(
            writer.mtime().unwrap(),
            &DefaultsWrite {
                interval: Some(Duration::from_secs(45)),
                timeout: Duration::from_secs(8),
                connect_timeout: Some(Duration::from_secs(3)),
                failure_threshold: 4,
                recovery_threshold: 3,
                degraded_threshold: 2,
                alert_cooldown: Duration::from_secs(1200),
            },
            &WebhookWrite::Replace("https://hooks.example.com/beacon".into()),
            &EmailWrite::Replace {
                section: EmailSection {
                    host: "smtp.example.com".into(),
                    port: Some(2525),
                    security: Security::Tls,
                    username: Some("beacon".into()),
                    password: Some("hunter2".into()),
                    from: "beacon@example.com".into(),
                    to: vec!["oncall@example.com".into()],
                    follow_ups: false,
                },
            },
        )
        .unwrap();

    let written = std::fs::read_to_string(&path).unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(
        config.unknown_keys,
        vec![],
        "the dashboard wrote a key BEACON calls unknown:\n{written}"
    );
}
