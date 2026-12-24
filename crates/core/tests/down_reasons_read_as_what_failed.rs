//! A failed check reads as the check that failed, not as a transport error.
//!
//! Rationale (row 5.1): a certificate nearing expiry reported "tls handshake
//! failed: …" and a low header score reported "unexpected status 200", so an
//! alert described a failure that never happened.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::DownReason;

#[test]
fn a_failed_check_displays_its_own_sentence() {
    let reason = DownReason::Check("certificate expires in 3 days".into());
    assert_eq!(reason.to_string(), "certificate expires in 3 days");
}

#[test]
fn a_failed_check_round_trips_through_its_stored_form() {
    let reason = DownReason::Check("security header score 40 is under the floor of 60".into());
    let json = serde_json::to_string(&reason).unwrap();
    assert_eq!(
        json,
        r#"{"kind":"Check","detail":"security header score 40 is under the floor of 60"}"#
    );
    assert_eq!(serde_json::from_str::<DownReason>(&json).unwrap(), reason);
}
