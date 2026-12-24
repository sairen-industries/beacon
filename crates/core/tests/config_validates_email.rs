//! `[notifier.email]` is checked before anything is sent: a bad address, an
//! empty recipient list or credentials over a plaintext connection are
//! refused with a message naming the problem.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::config::{Config, EmailSection, Security};

fn email(toml_text: &str) -> EmailSection {
    let config: Config = toml::from_str(toml_text).unwrap();
    config.notifier.email.expect("an email section")
}

const COMPLETE: &str = r#"
[notifier.email]
host = "smtp.example.com"
from = "beacon@example.com"
to = ["oncall@example.com", "Ops Team <ops@example.com>"]
"#;

#[test]
fn a_complete_section_is_valid() {
    let section = email(COMPLETE);
    assert_eq!(section.validate(), Ok(()));
    assert_eq!(section.security, Security::Starttls);
    assert_eq!(section.port(), 587);
}

#[test]
fn an_empty_recipient_list_is_refused() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
from = "beacon@example.com"
to = []
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("to"), "{err}");
}

#[test]
fn a_bad_address_is_refused() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
from = "beacon@example.com"
to = ["not an address"]
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("not an address"), "{err}");
}

#[test]
fn a_bad_sender_is_refused() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
from = "beacon at example"
to = ["oncall@example.com"]
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("beacon at example"), "{err}");
}

#[test]
fn an_empty_host_is_refused() {
    let section = email(
        r#"
[notifier.email]
host = "  "
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("host"), "{err}");
}

#[test]
fn credentials_over_plaintext_are_refused() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
security = "none"
username = "beacon"
password = "s3cret"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("clear text"), "{err}");
    assert!(
        !err.contains("s3cret"),
        "the password must not appear: {err}"
    );
}

#[test]
fn a_password_without_a_username_is_refused() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
password = "s3cret"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
    );
    let err = section
        .validate()
        .expect_err("validate must refuse this section");
    assert!(err.contains("username"), "{err}");
    assert!(
        !err.contains("s3cret"),
        "the password must not appear: {err}"
    );
}

#[test]
fn the_env_var_sets_the_password() {
    let mut config: Config = toml::from_str(COMPLETE).unwrap();
    config.apply_env_override("BEACON__NOTIFIER__EMAIL__PASSWORD", "s3cret");
    assert_eq!(
        config.notifier.email.unwrap().password.as_deref(),
        Some("s3cret")
    );
}

#[test]
fn the_env_var_is_ignored_without_an_email_section() {
    let mut config = Config::default();
    config.apply_env_override("BEACON__NOTIFIER__EMAIL__PASSWORD", "s3cret");
    assert!(config.notifier.email.is_none());
}

#[test]
fn implicit_tls_defaults_to_465() {
    let section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
security = "tls"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
    );
    assert_eq!(section.security, Security::Tls);
    assert_eq!(section.port(), 465);
}

#[test]
fn plaintext_defaults_to_25_and_an_explicit_port_wins() {
    let mut section = email(
        r#"
[notifier.email]
host = "smtp.example.com"
security = "none"
from = "beacon@example.com"
to = ["oncall@example.com"]
"#,
    );
    assert_eq!(section.security, Security::Plaintext);
    assert_eq!(section.port(), 25);
    section.port = Some(2525);
    assert_eq!(section.port(), 2525);
}

#[test]
fn security_tags_match_the_toml_spelling() {
    assert_eq!(Security::Starttls.tag(), "starttls");
    assert_eq!(Security::Tls.tag(), "tls");
    assert_eq!(Security::Plaintext.tag(), "none");
}

#[test]
fn debug_output_never_shows_the_password() {
    let mut section = email(COMPLETE);
    section.username = Some("beacon".into());
    section.password = Some("s3cret".into());
    let debug = format!("{section:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
    assert!(debug.contains("smtp.example.com"), "{debug}");
}
