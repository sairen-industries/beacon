//! The UI's API types are generated from the Rust types the API serializes,
//! and the committed file is current.
//!
//! Rationale (row 7.1): a renamed Rust field must become a TypeScript
//! compile error, not a blank cell. The gate runs this test, so CI fails on
//! a stale file.

#![cfg(feature = "ts")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[test]
fn generated_types_are_current() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/src/generated/api.ts");
    let fresh = beacon_core::api::typegen::render();
    if std::env::var_os("BEACON_WRITE_GENERATED").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &fresh).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == fresh,
        "ui/src/generated/api.ts is stale. Regenerate it:\n  BEACON_WRITE_GENERATED=1 cargo test -p beacon-core --test generated_types_are_current\nthen rebuild ui/ and commit both."
    );
}
