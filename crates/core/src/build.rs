//! Which build is running: BEACON's version and the commit it was built from.
//!
//! Rationale: the version alone is the same for every build between
//! releases. `COMMIT` comes from `build.rs` (HEAD's short hash, the Docker
//! build arg, or "unknown"), and `/metrics`, the startup log and
//! `beacon --version` all read it from here.

/// BEACON's Cargo version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit this binary was built from, or "unknown".
pub const COMMIT: &str = env!("BEACON_COMMIT");

/// `beacon --version`'s text after the name: "0.1.0 (0123456789ab)".
pub const VERSION_LINE: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("BEACON_COMMIT"), ")");
