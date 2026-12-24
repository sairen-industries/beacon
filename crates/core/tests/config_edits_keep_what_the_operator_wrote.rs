//! A customer's beacon.toml is hand-written and version-controlled. A GUI
//! edit must change only the values it was asked to: every comment, every
//! key BEACON does not model, and every target's position stay as written.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::config::writer::{ConfigWriter, DefaultsWrite, EmailWrite, WebhookWrite};
use beacon_core::config::{Config, TargetSection};

const FIXTURE: &str = r#"# Production sites.
[store]
path = "/tmp/b.db"

# The shop. Owned by the web team.
[[target]]
name = "shop"
url = "https://shop.example.com/"
timeout = "10s"  # slow host
owner = "web-team"   # not a BEACON key

# Checked every 30 s because checkout is critical.
[target.settings.web-vitals.uptime]
# Checkout redirects; follow it.
follow_redirects = 3

[[target]]
name = "blog"
url = "https://blog.example.com/"
"#;

const INLINE_FIXTURE: &str = r#"[store]
path = "/tmp/b.db"

[[target]]
name = "shop"
url = "https://shop.example.com/"
settings = { web-vitals = { uptime = { expect_status = 301 } } }
"#;

fn write_file(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (dir, path)
}

/// The target as the loader reads it, so every known field round-trips the
/// way the API would send it back.
fn loaded(path: &std::path::Path, name: &str) -> TargetSection {
    Config::load(path)
        .unwrap()
        .target
        .into_iter()
        .find(|t| t.name == name)
        .expect("target in fixture")
}

fn replace_once(haystack: &str, from: &str, to: &str) -> String {
    assert_eq!(
        haystack.matches(from).count(),
        1,
        "fixture must contain {from:?} exactly once"
    );
    haystack.replacen(from, to, 1)
}

#[test]
fn an_edit_changes_only_the_changed_value() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    shop.timeout = Some(std::time::Duration::from_secs(20));

    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let expected = replace_once(
        FIXTURE,
        "timeout = \"10s\"  # slow host",
        "timeout = \"20s\"  # slow host",
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn a_rename_keeps_position_and_comments() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut store = loaded(&path, "shop");
    store.name = "store".into();

    w.rename_target(w.mtime().unwrap(), "shop", &store).unwrap();

    let expected = replace_once(FIXTURE, "name = \"shop\"", "name = \"store\"");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn a_changed_setting_keeps_the_comments_around_it() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    let uptime = shop
        .settings
        .get_mut("web-vitals")
        .and_then(|m| m.get_mut("uptime"))
        .and_then(toml::Value::as_table_mut)
        .expect("uptime settings in fixture");
    uptime.insert("follow_redirects".into(), toml::Value::Integer(5));

    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let expected = replace_once(FIXTURE, "follow_redirects = 3", "follow_redirects = 5");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn a_cleared_field_is_removed_and_the_rest_kept() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    shop.timeout = None;

    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let expected = replace_once(FIXTURE, "timeout = \"10s\"  # slow host\n", "");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn inline_settings_are_edited_in_place() {
    let (_dir, path) = write_file(INLINE_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    let uptime = shop
        .settings
        .get_mut("web-vitals")
        .and_then(|m| m.get_mut("uptime"))
        .and_then(toml::Value::as_table_mut)
        .expect("uptime settings in fixture");
    uptime.insert("expect_status".into(), toml::Value::Integer(302));

    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    let reloaded = loaded(&path, "shop");
    assert_eq!(
        reloaded.settings["web-vitals"]["uptime"]
            .get("expect_status")
            .and_then(toml::Value::as_integer),
        Some(302),
        "the edited value must load back: {after}"
    );
    assert_eq!(
        after.matches("settings").count(),
        1,
        "exactly one `settings` key for the target: {after}"
    );
    assert!(
        !after.contains("[target.settings"),
        "the inline table must not be converted to a table header: {after}"
    );
}

// Positive control: a refused rename already leaves the file untouched.
#[test]
fn a_rename_onto_an_existing_name_is_refused_and_the_file_unchanged() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut blog = loaded(&path, "shop");
    blog.name = "blog".into();

    let err = w.rename_target(w.mtime().unwrap(), "shop", &blog);

    assert!(
        err.is_err(),
        "renaming onto an existing name must be refused"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), FIXTURE);
}

/// Every unchanged value here is spelled differently from how BEACON would
/// write it (`"60s"` formats as `"1m"`, a literal string as a basic one,
/// hex as decimal), so rewriting an equal value would show in the bytes.
const SPELLED_FIXTURE: &str = r#"[store]
path = "/tmp/b.db"

[[target]]
name = 'shop'
url = 'https://shop.example.com/'
interval = "60s"  # once a minute
timeout = "10s"
expect_status = 0x12D

[target.settings.web-vitals.uptime]
follow_redirects = 0x3
"#;

#[test]
fn an_unrelated_edit_keeps_each_value_as_spelled() {
    let (_dir, path) = write_file(SPELLED_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    shop.timeout = Some(std::time::Duration::from_secs(20));

    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let expected = replace_once(SPELLED_FIXTURE, "timeout = \"10s\"", "timeout = \"20s\"");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}

/// Every comment and unknown key of `FIXTURE`'s shop target, and the blog
/// target, are still in `text`.
fn assert_kept(text: &str) {
    for kept in [
        "# Production sites.",
        "# The shop. Owned by the web team.",
        "timeout = \"10s\"  # slow host",
        "owner = \"web-team\"   # not a BEACON key",
        "# Checked every 30 s because checkout is critical.",
        "# Checkout redirects; follow it.",
        "follow_redirects = 3",
        "name = \"blog\"\nurl = \"https://blog.example.com/\"",
    ] {
        assert!(text.contains(kept), "{kept:?} kept in:\n{text}");
    }
}

#[test]
fn switching_a_target_between_url_and_host_keeps_comments() {
    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());

    let mut shop = loaded(&path, "shop");
    shop.url = None;
    shop.host = Some("db.internal".into());
    shop.port = Some(5432);
    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("https://shop.example.com/"),
        "the url is gone:\n{text}"
    );
    assert!(
        text.contains("host = \"db.internal\""),
        "host written:\n{text}"
    );
    assert!(text.contains("port = 5432"), "port written:\n{text}");
    assert_kept(&text);
    let host = loaded(&path, "shop");
    assert_eq!(host.url, None);
    assert_eq!(host.host.as_deref(), Some("db.internal"));
    assert_eq!(host.port, Some(5432));

    let mut back = host;
    back.url = Some("https://shop.example.com/".into());
    back.host = None;
    back.port = None;
    w.upsert_target(w.mtime().unwrap(), &back).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("db.internal"), "the host is gone:\n{text}");
    assert!(!text.contains("port ="), "the port is gone:\n{text}");
    assert_kept(&text);
    let url = loaded(&path, "shop");
    assert_eq!(url.url.as_deref(), Some("https://shop.example.com/"));
    assert_eq!(url.host, None);
    assert_eq!(url.port, None);
}

const HOST_FIXTURE: &str = r#"[store]
path = "/tmp/b.db"

# The backup box. Owned by ops.
[[target]]
name = "backup"
host = "backup.internal"
port = 22
"#;

/// 22 characters of the allowed alphabet.
const HEARTBEAT_TOKEN: &str = "q3M1x0y7Vb2dQeFhK9sTzA";

#[test]
fn switching_a_target_to_a_heartbeat_removes_url_host_and_port() {
    let (_dir, path) = write_file(HOST_FIXTURE);
    let w = ConfigWriter::new(path.clone());

    let mut backup = loaded(&path, "backup");
    backup.host = None;
    backup.port = None;
    backup.heartbeat = Some(HEARTBEAT_TOKEN.into());
    w.upsert_target(w.mtime().unwrap(), &backup).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(&format!("heartbeat = \"{HEARTBEAT_TOKEN}\"")),
        "heartbeat written:\n{text}"
    );
    assert!(!text.contains("host ="), "the host is gone:\n{text}");
    assert!(!text.contains("port ="), "the port is gone:\n{text}");
    assert!(!text.contains("url ="), "no url appears:\n{text}");
    assert!(
        text.contains("# The backup box. Owned by ops.\n[[target]]"),
        "the comment above the table is kept:\n{text}"
    );
    let heartbeat = loaded(&path, "backup");
    assert_eq!(heartbeat.heartbeat.as_deref(), Some(HEARTBEAT_TOKEN));
    assert_eq!(heartbeat.url, None);
    assert_eq!(heartbeat.host, None);
    assert_eq!(heartbeat.port, None);
}

#[test]
fn a_new_heartbeat_target_is_written_with_its_token() {
    let (_dir, path) = write_file(HOST_FIXTURE);
    let w = ConfigWriter::new(path.clone());

    let mut nightly = loaded(&path, "backup");
    nightly.name = "nightly".into();
    nightly.host = None;
    nightly.port = None;
    nightly.heartbeat = Some(HEARTBEAT_TOKEN.into());
    w.upsert_target(w.mtime().unwrap(), &nightly).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with(HOST_FIXTURE),
        "the existing target is untouched:\n{text}"
    );
    let written = loaded(&path, "nightly");
    assert_eq!(written.heartbeat.as_deref(), Some(HEARTBEAT_TOKEN));
    assert_eq!(written.host, None);
    assert_eq!(written.port, None);
}

const SETTINGS_FIXTURE: &str = r#"[defaults]
interval = "30s"   # one probe per half minute
timeout = "10s"

# Alerts go to the ops relay.
[[notifier.webhook]]
url = "https://hooks.example.com/old"
note = "ops relay"   # not a BEACON key
"#;

/// `[defaults]` as the loader reads it, so every value the form would send
/// back round-trips.
fn loaded_defaults(path: &std::path::Path) -> DefaultsWrite {
    let d = Config::load(path).unwrap().defaults;
    DefaultsWrite {
        interval: Some(d.interval),
        timeout: d.timeout,
        connect_timeout: Some(d.connect_timeout),
        failure_threshold: d.failure_threshold,
        recovery_threshold: d.recovery_threshold,
        degraded_threshold: d.degraded_threshold,
        alert_cooldown: d.alert_cooldown,
    }
}

#[test]
fn a_defaults_save_keeps_inline_comments() {
    let (_dir, path) = write_file(SETTINGS_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut defaults = loaded_defaults(&path);
    defaults.interval = Some(std::time::Duration::from_secs(60));

    w.upsert_settings(
        w.mtime().unwrap(),
        &defaults,
        &WebhookWrite::Unchanged,
        &EmailWrite::Unchanged,
    )
    .unwrap();

    // Keys the fixture lacks are appended to `[defaults]`, so the check is
    // per line. BEACON writes 60 s as humantime formats it: `"1m"`.
    let after = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = after.lines().collect();
    assert!(
        lines.contains(&"interval = \"1m\"   # one probe per half minute"),
        "the interval line must keep its comment: {after}"
    );
    for line in SETTINGS_FIXTURE
        .lines()
        .filter(|l| !l.starts_with("interval ="))
    {
        assert!(
            lines.contains(&line),
            "fixture line {line:?} must survive the save: {after}"
        );
    }
}

#[test]
fn a_webhook_replace_keeps_the_rest_of_its_table() {
    let (_dir, path) = write_file(SETTINGS_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let defaults = loaded_defaults(&path);

    w.upsert_settings(
        w.mtime().unwrap(),
        &defaults,
        &WebhookWrite::Replace("https://hooks.example.com/new".into()),
        &EmailWrite::Unchanged,
    )
    .unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = after.lines().collect();
    for line in [
        "# Alerts go to the ops relay.",
        "note = \"ops relay\"   # not a BEACON key",
        "url = \"https://hooks.example.com/new\"",
    ] {
        assert!(
            lines.contains(&line),
            "line {line:?} must be in the saved file: {after}"
        );
    }
    assert!(
        !after.contains("hooks.example.com/old"),
        "the old URL must be gone: {after}"
    );
}

/// `"60s"` formats as `"1m"`, so rewriting the equal value would show.
const SPELLED_DEFAULTS_FIXTURE: &str = r#"[defaults]
interval = "60s"   # once a minute
timeout = "10s"
"#;

#[test]
fn a_defaults_save_keeps_each_equal_duration_as_spelled() {
    let (_dir, path) = write_file(SPELLED_DEFAULTS_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut defaults = loaded_defaults(&path);
    defaults.timeout = std::time::Duration::from_secs(20);

    w.upsert_settings(
        w.mtime().unwrap(),
        &defaults,
        &WebhookWrite::Unchanged,
        &EmailWrite::Unchanged,
    )
    .unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = after.lines().collect();
    assert!(
        lines.contains(&"interval = \"60s\"   # once a minute"),
        "an unchanged interval must stay as the operator spelled it: {after}"
    );
    assert!(
        lines.contains(&"timeout = \"20s\""),
        "the edited timeout must be written: {after}"
    );
}

/// `defaults`, `notifier` and the webhook list written inline rather than as
/// `[table]` headers: `Config::load` accepts each, so a save must edit them
/// where they stand instead of replacing them.
const INLINE_SETTINGS_FIXTURE: &str = r#"defaults = { interval = "30s", note = "tuned for the shop" }
notifier = { webhook = [{ url = "https://hooks.example.com/old", note = "ops relay" }], email = { host = "smtp.example.com", from = "beacon@example.com", to = ["ops@example.com"] } }
"#;

#[test]
fn an_inline_defaults_table_is_edited_in_place() {
    let (_dir, path) = write_file(INLINE_SETTINGS_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let mut defaults = loaded_defaults(&path);
    defaults.interval = Some(std::time::Duration::from_secs(60));

    w.upsert_settings(
        w.mtime().unwrap(),
        &defaults,
        &WebhookWrite::Unchanged,
        &EmailWrite::Unchanged,
    )
    .unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains(r#"note = "tuned for the shop""#),
        "a key BEACON does not model must survive in an inline defaults table: {after}"
    );
    assert!(
        !after.contains("[defaults]"),
        "the inline table must not be rewritten as a [defaults] section: {after}"
    );
    assert_eq!(
        Config::load(&path).unwrap().defaults.interval,
        std::time::Duration::from_secs(60)
    );
}

#[test]
fn a_webhook_replace_edits_an_inline_notifier_in_place() {
    let (_dir, path) = write_file(INLINE_SETTINGS_FIXTURE);
    let w = ConfigWriter::new(path.clone());
    let defaults = loaded_defaults(&path);

    w.upsert_settings(
        w.mtime().unwrap(),
        &defaults,
        &WebhookWrite::Replace("https://hooks.example.com/new".into()),
        &EmailWrite::Unchanged,
    )
    .unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains(r#"note = "ops relay""#),
        "the webhook's other keys must survive: {after}"
    );
    assert!(
        !after.contains("hooks.example.com/old"),
        "the old URL must be gone: {after}"
    );
    let config = Config::load(&path).unwrap();
    assert_eq!(
        config.notifier.webhook.len(),
        1,
        "exactly one webhook: {after}"
    );
    assert_eq!(
        config.notifier.webhook[0].url,
        "https://hooks.example.com/new"
    );
    assert!(
        config.notifier.email.is_some(),
        "email beside the webhook must survive a webhook save: {after}"
    );
}

#[test]
fn a_new_scope_is_written_as_its_own_table() {
    use beacon_core::config::ScopeSection;

    let (_dir, path) = write_file(FIXTURE);
    let w = ConfigWriter::new(path.clone());
    // `shop` stands first and already has a `[target.settings…]` table:
    // its scope must not land under `blog`, the `[[target]]` after it.
    let mut shop = loaded(&path, "shop");
    shop.scope = Some(ScopeSection {
        guest: Some("pve1/ct/101".into()),
        ..ScopeSection::default()
    });
    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.lines()
            .filter(|l| l.trim() == "[target.scope]")
            .count(),
        1,
        "{text}"
    );
    assert!(!text.contains("scope = {"), "not an inline table: {text}");
    let header = text.find("[target.scope]").unwrap();
    let blog = text.find("name = \"blog\"").unwrap();
    assert!(header < blog, "the table is shop's, not blog's: {text}");
    assert_eq!(
        loaded(&path, "shop").scope.unwrap().guest.as_deref(),
        Some("pve1/ct/101")
    );
    assert_eq!(loaded(&path, "blog").scope, None);
    assert_kept(&text);

    // A new target's scope is its own table too.
    let mut wiki = loaded(&path, "blog");
    wiki.name = "wiki".into();
    wiki.scope = Some(ScopeSection {
        exporter: Some("blog".into()),
        units: vec!["wiki.service".into()],
        ..ScopeSection::default()
    });
    w.upsert_target(w.mtime().unwrap(), &wiki).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.lines()
            .filter(|l| l.trim() == "[target.scope]")
            .count(),
        2,
        "{text}"
    );
    assert!(!text.contains("scope = {"), "not an inline table: {text}");
    assert_eq!(loaded(&path, "wiki").scope.unwrap().units, ["wiki.service"]);
    assert_eq!(loaded(&path, "blog").scope, None);
}

#[test]
fn an_unrelated_edit_keeps_a_scope_list_written_empty() {
    // `units = []` loads as no units, the same as no `units` key. A save
    // that does not touch the scope must still leave the line where the
    // operator put it.
    let fixture = r#"[store]
path = "/tmp/b.db"

[[target]]
name = "shop"
url = "https://shop.example.com/"
timeout = "10s"

[target.scope]
guest = "pve1/ct/101"
units = []  # none yet
containers = []
"#;
    let (_dir, path) = write_file(fixture);
    let w = ConfigWriter::new(path.clone());
    let mut shop = loaded(&path, "shop");
    shop.timeout = Some(std::time::Duration::from_secs(20));
    w.upsert_target(w.mtime().unwrap(), &shop).unwrap();

    let expected = replace_once(fixture, "timeout = \"10s\"", "timeout = \"20s\"");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
}
