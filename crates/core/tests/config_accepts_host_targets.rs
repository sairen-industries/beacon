//! A target can be a machine as well as a website: `[[target]]` takes a
//! `host` (with an optional `port`) in place of a `url`. A malformed host,
//! or a target naming both or neither, skips only that target, with a
//! message saying what to write instead, so one typo never stops the rest.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{Ipv4Addr, Ipv6Addr};

use beacon_core::config::{parse_host, Config, ConfigError};
use beacon_core::domain::{Address, Target};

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
fn a_host_target_loads() {
    let (targets, errors) = load(
        r#"
[[target]]
name = "db"
host = "db.internal"
port = 5432

[[target]]
name = "router"
host = "10.0.0.5"
"#,
    );

    assert!(errors.is_empty(), "no errors: {errors:?}");
    assert_eq!(targets.len(), 2);
    assert_eq!(
        targets[0].address,
        Address::Host {
            host: url::Host::Domain("db.internal".into()),
            port: Some(5432),
        }
    );
    assert_eq!(
        targets[1].address,
        Address::Host {
            host: url::Host::Ipv4(Ipv4Addr::new(10, 0, 0, 5)),
            port: None,
        }
    );
}

#[test]
fn bare_and_bracketed_ipv6_hosts_are_the_same() {
    let (targets, errors) = load(
        r#"
[[target]]
name = "bare"
host = "2001:db8::1"
port = 22

[[target]]
name = "bracketed"
host = "[2001:db8::1]"
port = 22
"#,
    );

    assert!(errors.is_empty(), "no errors: {errors:?}");
    let expected = Address::Host {
        host: url::Host::Ipv6("2001:db8::1".parse::<Ipv6Addr>().unwrap()),
        port: Some(22),
    };
    assert_eq!(targets[0].address, expected);
    assert_eq!(targets[1].address, expected);
    assert_eq!(parse_host("2001:db8::1"), parse_host("[2001:db8::1]"));
}

#[test]
fn a_port_or_scheme_in_host_is_a_named_target_error() {
    let cases = [
        (
            r#"host = "db.internal:5432""#,
            "put the port in port = …, not in host",
        ),
        (
            r#"host = "10.0.0.5:22""#,
            "put the port in port = …, not in host",
        ),
        (
            r#"host = "[2001:db8::1]:22""#,
            "put the port in port = …, not in host",
        ),
        (
            r#"host = "https://db.internal""#,
            "host is a name or address, not a url",
        ),
        (
            r#"host = "db/internal""#,
            "host must not contain / or spaces",
        ),
        (
            r#"host = "db internal""#,
            "host must not contain / or spaces",
        ),
        (r#"host = """#, "host must not be empty"),
    ];
    for (bad, expected) in cases {
        assert_eq!(only_bad_is_skipped(bad), expected, "for {bad}");
    }
}

#[test]
fn a_host_the_url_crate_rejects_is_an_invalid_host() {
    let message = only_bad_is_skipped(r#"host = "db<internal""#);
    assert!(
        message.starts_with("invalid host: "),
        "message names the host as invalid: {message}"
    );
}

#[test]
fn url_and_host_together_or_neither_is_an_error() {
    assert_eq!(
        only_bad_is_skipped(
            r#"url = "https://db.example.com/"
host = "db.internal""#
        ),
        "set only one of url, host and heartbeat"
    );
    assert_eq!(only_bad_is_skipped(""), "set url, host or heartbeat");
}

#[test]
fn port_beside_url_is_an_error() {
    assert_eq!(
        only_bad_is_skipped(
            r#"url = "https://db.example.com/"
port = 8443"#
        ),
        "port applies to a host; a url carries its own port"
    );
}

#[test]
fn port_zero_is_an_error() {
    assert_eq!(
        only_bad_is_skipped(
            r#"host = "db.internal"
port = 0"#
        ),
        "port must be 1-65535"
    );
}
