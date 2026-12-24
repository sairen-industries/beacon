//! Proves a build is stamped with the commit it was built from.
//!
//! Rationale: every build between releases carries the same Cargo version,
//! so an operator redeploying test builds could not tell from `/metrics` or
//! the log which one is running. Built from a checkout, the stamp is HEAD's
//! short hash; the Docker build, which has no `.git`, passes it in (the
//! gate's real-site step checks that path).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

#[test]
fn a_checkout_build_names_head() {
    let head = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run git");
    assert!(
        head.status.success(),
        "this test runs inside a git checkout"
    );
    let head = String::from_utf8(head.stdout).unwrap();

    assert_eq!(beacon_core::build::COMMIT, head.trim());
}
