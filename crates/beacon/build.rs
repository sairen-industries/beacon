//! Rebuilds the UI when npm is available and sources changed.
//!
//! Rationale: `ui/dist` is committed so a clone can `cargo build` with no Node
//! toolchain. When npm IS present we rebuild, so a developer editing the UI
//! does not silently ship stale assets.

fn main() {
    println!("cargo:rerun-if-changed=../../ui/src");
    println!("cargo:rerun-if-changed=../../ui/index.html");

    // The Docker builder stage sets this: the UI was already built by a
    // dedicated Node stage and copied in, and the Rust stage has no npm.
    println!("cargo:rerun-if-env-changed=BEACON_SKIP_UI_BUILD");
    if std::env::var_os("BEACON_SKIP_UI_BUILD").is_some() {
        return;
    }

    if std::process::Command::new("npm")
        .arg("--version")
        .output()
        .is_err()
    {
        println!("cargo:warning=npm not found; using committed ui/dist");
        return;
    }
    let status = std::process::Command::new("npm")
        .args(["run", "build"])
        .current_dir("../../ui")
        .status();
    match status {
        Ok(s) if s.success() => {}
        _ => println!("cargo:warning=ui build failed; using committed ui/dist"),
    }
}
