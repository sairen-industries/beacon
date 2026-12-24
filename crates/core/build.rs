//! Stamps the build with the commit it was built from, as `BEACON_COMMIT`.
//!
//! Rationale: every build between releases carries the same Cargo version,
//! so an operator redeploying test builds could not tell which one is
//! running. A `BEACON_COMMIT` in the environment wins: the Docker build
//! passes it as a build arg, since `.git` never reaches its build context.
//! Otherwise git names HEAD, and without git the stamp is "unknown".

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=BEACON_COMMIT");
    let commit = std::env::var("BEACON_COMMIT")
        .ok()
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .or_else(from_git)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=BEACON_COMMIT={commit}");
}

/// HEAD's short hash, with a rerun whenever HEAD moves.
fn from_git() -> Option<String> {
    let git_dir = git(&["rev-parse", "--absolute-git-dir"])?;
    // A commit, checkout or reset rewrites HEAD or appends to its reflog.
    // A watched path that does not exist would rerun this script on every
    // build, so only existing ones are watched.
    for file in ["HEAD", "logs/HEAD"] {
        let path = std::path::Path::new(&git_dir).join(file);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    git(&["rev-parse", "--short=12", "HEAD"])
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}
