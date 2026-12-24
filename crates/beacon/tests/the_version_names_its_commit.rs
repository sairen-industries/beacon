//! `beacon --version` names the commit the binary was built from.
//!
//! Rationale: between releases every build reports the same Cargo version,
//! so the version alone cannot tell one test build from the next.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

#[test]
fn the_version_line_carries_the_commit() {
    let output = Command::new(env!("CARGO_BIN_EXE_beacon"))
        .env_clear()
        .arg("--version")
        .output()
        .expect("run the beacon binary");
    assert!(output.status.success());

    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "beacon {} ({})\n",
            env!("CARGO_PKG_VERSION"),
            beacon_core::build::COMMIT
        )
    );
}
