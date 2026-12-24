//! A target can be a job that calls BEACON: `[[target]]` takes a
//! `heartbeat` token in place of a `url` or `host`. A malformed or reused
//! token, or a heartbeat set beside another address, skips only that
//! target, with a message that names the target and never the token, so
//! one typo never stops the rest and no secret reaches a log line.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::config::{Config, ConfigError};
use beacon_core::domain::{Address, Target};

/// 22 characters of the allowed alphabet.
const TOKEN: &str = "q3M1x0y7Vb2dQeFhK9sTzA";

/// A config with one valid URL target, "good", and then `bad`'s body.
fn beside_a_good_target(bad: &str) -> String {
    format!(
        r#"
[[target]]
name = "good"
url = "https://example.com/health"

[[target]]
name = "bad"
{bad}
"#
    )
}

fn load(toml: &str) -> (Vec<Target>, Vec<ConfigError>) {
    let config: Config = toml::from_str(toml).expect("the file itself parses");
    config.into_targets()
}

/// The one error, which must be for "bad", while "good" loads.
fn only_bad_is_skipped(bad: &str) -> String {
    let (targets, errors) = load(&beside_a_good_target(bad));
    let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["good"], "only the valid sibling loads for {bad:?}");
    match errors.as_slice() {
        [ConfigError::Target(name, message)] => {
            assert_eq!(name, "bad");
            message.clone()
        }
        other => panic!("expected one target error for {bad:?}, got {other:?}"),
    }
}

#[test]
fn a_heartbeat_target_loads() {
    let (targets, errors) = load(&format!(
        r#"
[[target]]
name = "nightly backup"
heartbeat = "{TOKEN}"
"#
    ));

    assert!(errors.is_empty(), "no errors: {errors:?}");
    assert_eq!(targets.len(), 1);
    match &targets[0].address {
        Address::Heartbeat { token } => assert_eq!(token.as_secret(), TOKEN),
        other => panic!("expected a heartbeat address, got {other:?}"),
    }
}

#[test]
fn url_host_and_heartbeat_are_exclusive() {
    let only_one = "set only one of url, host and heartbeat";
    assert_eq!(
        only_bad_is_skipped(&format!(
            r#"url = "https://db.example.com/"
heartbeat = "{TOKEN}""#
        )),
        only_one
    );
    assert_eq!(
        only_bad_is_skipped(&format!(
            r#"host = "db.internal"
heartbeat = "{TOKEN}""#
        )),
        only_one
    );
    assert_eq!(only_bad_is_skipped(""), "set url, host or heartbeat");
}

#[test]
fn port_beside_heartbeat_is_an_error() {
    assert_eq!(
        only_bad_is_skipped(&format!(
            r#"heartbeat = "{TOKEN}"
port = 8443"#
        )),
        "port applies to a host"
    );
}

#[test]
fn a_short_or_malformed_token_is_a_named_target_error() {
    let expected = "heartbeat token must be 22-64 characters of A-Z, a-z, 0-9, - and _";
    for bad in [
        "short",
        "q3M1x0y7Vb2dQeFhK9sTz",   // 21 characters
        "q3M1x0y7Vb2dQeFhK9sTz+A", // `+` is not url-safe
        "q3M1x0y7Vb2dQeFhK9sT zA", // a space
    ] {
        let message = only_bad_is_skipped(&format!(r#"heartbeat = "{bad}""#));
        assert_eq!(message, expected, "for {bad:?}");
        assert!(!message.contains(bad), "the token is never echoed");
    }
}

#[test]
fn a_duplicate_token_skips_the_later_target_and_names_the_first() {
    let (targets, errors) = load(&format!(
        r#"
[[target]]
name = "nightly backup"
heartbeat = "{TOKEN}"

[[target]]
name = "weekly report"
heartbeat = "{TOKEN}"
"#
    ));

    let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["nightly backup"], "the first keeps its token");
    match errors.as_slice() {
        [ConfigError::Target(name, message)] => {
            assert_eq!(name, "weekly report", "the later target is skipped");
            assert_eq!(
                message,
                "heartbeat token already used by target \"nightly backup\""
            );
            assert!(!message.contains(TOKEN), "the error never shows the token");
            let shown = ConfigError::Target(name.clone(), message.clone()).to_string();
            assert!(!shown.contains(TOKEN), "nor does its Display: {shown}");
        }
        other => panic!("expected one target error, got {other:?}"),
    }
}
