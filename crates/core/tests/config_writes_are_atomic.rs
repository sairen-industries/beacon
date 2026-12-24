//! The config file is the source of truth and customers hand-edit it. A write
//! that loses their comments, or that truncates the file on a crash, breaks
//! the promise that the file is real.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, SystemTime};

use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, TargetSection};

fn write_file(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (dir, path)
}

const BASE: &str = r#"# BEACON configuration
# Keep this file in version control.

[store]
path = "/var/lib/beacon/beacon.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

fn section(name: &str, url: &str) -> TargetSection {
    TargetSection {
        name: name.into(),
        url: Some(url.into()),
        host: None,
        port: None,
        heartbeat: None,
        interval: None,
        timeout: None,
        connect_timeout: None,
        degraded_above: None,
        expect_status: None,
        failure_threshold: None,
        recovery_threshold: None,
        degraded_threshold: None,
        alert_cooldown: None,
        remind_every: None,
        settings: Default::default(),
        scope: None,
    }
}

#[test]
fn comments_survive_a_write() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    w.upsert_target(mtime, &section("web", "https://web.example.com/"))
        .unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("# BEACON configuration"),
        "header comment lost"
    );
    assert!(
        after.contains("# Keep this file in version control."),
        "comment lost"
    );
    assert!(after.contains("web"), "new target missing");
    assert!(after.contains("api"), "existing target lost");
}

#[test]
fn the_result_still_parses_and_yields_both_targets() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    w.upsert_target(mtime, &section("web", "https://web.example.com/"))
        .unwrap();

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(
        errors.is_empty(),
        "written config must be one the daemon accepts"
    );
    assert_eq!(targets.len(), 2);
}

#[test]
fn a_stale_mtime_is_rejected() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path);
    let stale = SystemTime::now() - Duration::from_secs(3600);

    let err = w.upsert_target(stale, &section("web", "https://web.example.com/"));

    assert!(
        err.is_err(),
        "a write against a stale mtime must be refused"
    );
}

#[test]
fn upsert_replaces_an_existing_target_rather_than_duplicating_it() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    w.upsert_target(mtime, &section("api", "https://changed.example.com/"))
        .unwrap();

    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(targets.len(), 1, "editing must not duplicate the target");
    assert_eq!(
        targets[0].url().unwrap().as_str(),
        "https://changed.example.com/"
    );
}

#[test]
fn per_metric_settings_round_trip_through_a_write() {
    // `settings` is read with the `toml` crate but written back with
    // `toml_edit` (see `section_table`'s `toml_value_to_item` /
    // `toml_value_to_edit_value`); this pins that conversion actually
    // preserves values -- across every `toml::Value` variant it handles, not
    // just the one it happens to be easiest to construct -- rather than
    // silently dropping or corrupting the block a write was supposed to
    // carry forward. (Datetime is deliberately not exercised here: it needs
    // no conversion at all, since `toml::Value::Datetime` and
    // `toml_edit::Value::Datetime` are the same `toml_datetime::Datetime`
    // type re-exported by both crates.)
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    let mut section = section("api", "https://api.example.com/health");
    let mut metrics = std::collections::BTreeMap::new();

    // tls: a table holding a plain integer (the case the earlier version of
    // this test covered) plus a string and a boolean.
    let mut tls_settings = toml::value::Table::new();
    tls_settings.insert("warn_days".into(), toml::Value::Integer(14));
    tls_settings.insert("issuer".into(), toml::Value::String("Let's Encrypt".into()));
    tls_settings.insert("enabled".into(), toml::Value::Boolean(true));
    metrics.insert("tls".to_string(), toml::Value::Table(tls_settings));

    // uptime: a float, an array, and a table nested inside the metric's
    // table -- the two variants `toml_value_to_edit_value` recurses into.
    let mut uptime_settings = toml::value::Table::new();
    uptime_settings.insert("degraded_ratio".into(), toml::Value::Float(0.75));
    uptime_settings.insert(
        "regions".into(),
        toml::Value::Array(vec![
            toml::Value::String("us-east".into()),
            toml::Value::String("eu-west".into()),
        ]),
    );
    let mut retry = toml::value::Table::new();
    retry.insert("max_attempts".into(), toml::Value::Integer(3));
    retry.insert("backoff_ms".into(), toml::Value::Integer(500));
    uptime_settings.insert("retry".into(), toml::Value::Table(retry));
    metrics.insert("uptime".to_string(), toml::Value::Table(uptime_settings));

    section.settings.insert("web-vitals".to_string(), metrics);

    w.upsert_target(mtime, &section).unwrap();

    let config = Config::load(&path).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(
        errors.is_empty(),
        "written settings must still validate: {errors:?}"
    );
    let target = &targets[0];

    let tls = target
        .metric_settings("web-vitals", "tls")
        .expect("tls settings present");
    assert_eq!(tls.get("warn_days").and_then(|v| v.as_integer()), Some(14));
    assert_eq!(
        tls.get("issuer").and_then(|v| v.as_str()),
        Some("Let's Encrypt")
    );
    assert_eq!(tls.get("enabled").and_then(|v| v.as_bool()), Some(true));

    let uptime = target
        .metric_settings("web-vitals", "uptime")
        .expect("uptime settings present");
    assert_eq!(
        uptime.get("degraded_ratio").and_then(|v| v.as_float()),
        Some(0.75)
    );

    let regions = uptime
        .get("regions")
        .and_then(|v| v.as_array())
        .expect("regions array present");
    let regions: Vec<&str> = regions.iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(
        regions,
        vec!["us-east", "eu-west"],
        "array elements did not survive the write"
    );

    let retry = uptime.get("retry").expect("nested retry table present");
    assert_eq!(
        retry.get("max_attempts").and_then(|v| v.as_integer()),
        Some(3)
    );
    assert_eq!(
        retry.get("backoff_ms").and_then(|v| v.as_integer()),
        Some(500),
        "nested table-in-table value did not survive the write"
    );
}

#[test]
fn remove_deletes_only_the_named_target() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();
    w.upsert_target(mtime, &section("web", "https://web.example.com/"))
        .unwrap();

    let mtime = w.mtime().unwrap();
    w.remove_target(mtime, "api").unwrap();

    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].name, "web");
}

#[test]
fn removing_an_absent_target_is_an_error_not_a_silent_no_op() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path);
    let mtime = w.mtime().unwrap();

    assert!(w.remove_target(mtime, "nonexistent").is_err());
}

#[test]
fn a_malformed_target_key_is_refused_and_the_file_is_untouched() {
    let (_dir, path) = write_file("target = \"oops\"\n\n[store]\npath = \"/tmp/t.db\"\n");
    let before = std::fs::read_to_string(&path).unwrap();
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    let err = w
        .upsert_target(mtime, &section("web", "https://web.example.com/"))
        .expect_err("a non-array `target` key must be refused");

    assert!(
        err.to_string().contains(&path.display().to_string()),
        "error must name the real config path, got: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before,
        "the customer's file must not be modified by a refused write"
    );
}

#[test]
fn removing_from_a_malformed_config_refuses_rather_than_panicking() {
    let (_dir, path) = write_file("target = \"oops\"\n\n[store]\npath = \"/tmp/t.db\"\n");
    let w = ConfigWriter::new(path);
    let mtime = w.mtime().unwrap();

    // Must be an Err, not a panic.
    assert!(w.remove_target(mtime, "anything").is_err());
}

#[test]
fn a_rename_is_atomic_so_a_failed_write_cannot_lose_the_target() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());

    // A stale mtime forces the write to fail, standing in for a concurrent edit.
    let stale = SystemTime::now() - Duration::from_secs(3600);
    let err = w.rename_target(
        stale,
        "api",
        &section("api-v2", "https://api.example.com/health"),
    );

    assert!(err.is_err(), "a stale mtime must refuse the rename");

    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(
        targets.len(),
        1,
        "the original target must survive a failed rename"
    );
    assert_eq!(targets[0].name, "api", "the original name must survive");
}

#[test]
fn a_successful_rename_replaces_the_entry() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    w.rename_target(
        mtime,
        "api",
        &section("api-v2", "https://new.example.com/health"),
    )
    .expect("rename should succeed");

    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].name, "api-v2");
    assert_eq!(
        targets[0].url().unwrap().as_str(),
        "https://new.example.com/health"
    );
}

#[test]
fn renaming_onto_an_existing_name_is_rejected_not_a_silent_merge() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();
    w.upsert_target(mtime, &section("web", "https://web.example.com/"))
        .unwrap();

    let mtime = w.mtime().unwrap();
    let err = w.rename_target(mtime, "api", &section("web", "https://web.example.com/2"));

    assert!(
        err.is_err(),
        "renaming onto an existing name must be rejected"
    );
    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(
        targets.len(),
        2,
        "no targets may be lost or merged by a rejected rename"
    );
}

#[test]
fn renaming_an_absent_target_is_an_error_not_a_silent_no_op() {
    let (_dir, path) = write_file(BASE);
    let w = ConfigWriter::new(path);
    let mtime = w.mtime().unwrap();

    assert!(w
        .rename_target(
            mtime,
            "nonexistent",
            &section("web", "https://web.example.com/")
        )
        .is_err());
}

#[test]
fn a_target_key_inside_a_table_is_not_mistaken_for_a_malformed_root_key() {
    // Scoped to [store] by TOML semantics, so it is an unknown key the loader
    // ignores — not a malformed top-level `target`.
    let (_dir, path) =
        write_file("[store]\npath = \"/tmp/t.db\"\ntarget = \"not actually top level\"\n");
    let w = ConfigWriter::new(path.clone());
    let mtime = w.mtime().unwrap();

    w.upsert_target(mtime, &section("web", "https://web.example.com/"))
        .expect("a key scoped to [store] must not block editing");

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);
}
