//! `beacon backup` and `beacon restore`: the operator's front end to
//! `beacon_core::store::backup` (row 7.8).
//!
//! Rationale: an operator should never have to know where the database
//! lives or how to copy a WAL-mode SQLite file safely. Both commands read
//! the database path exactly as the daemon does (`[store] path`, then
//! `BEACON__STORE__PATH`), so they act on the file the daemon uses. The
//! logic, and every check that keeps the live database safe, lives in core;
//! this module only resolves the path, calls it and reports what happened.
//!
//! - **Backup runs beside the daemon.** It reads through a read-only
//!   connection and never takes the daemon lock.
//! - **Restore refuses a running daemon.** It takes the lock the daemon
//!   holds for its lifetime, so it fails with "stop it first" rather than
//!   swapping a file under a live process.

use std::path::{Path, PathBuf};

use anyhow::Context;
use beacon_core::config::Config;
use beacon_core::store::backup::{backup, restore};

/// `beacon backup`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub struct BackupArgs {
    /// Where to write the backup. Must not exist.
    pub file: PathBuf,
}

/// `beacon restore`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub struct RestoreArgs {
    /// The backup to restore. BEACON must be stopped.
    pub file: PathBuf,
}

/// The database path the daemon would use: `[store] path` after
/// `BEACON__STORE__PATH`.
pub fn store_path(config: &Path) -> anyhow::Result<PathBuf> {
    let mut config_file = Config::load(config)
        .with_context(|| format!("loading config from {}", config.display()))?;
    config_file.apply_env();
    Ok(config_file.store.path)
}

/// Prints `backed up <db> to <file> (<n> bytes)`.
pub fn run_backup(config: &Path, args: BackupArgs) -> anyhow::Result<()> {
    let db = store_path(config)?;
    let size = backup(&db, &args.file)?;
    println!(
        "backed up {} to {} ({size} bytes)",
        db.display(),
        args.file.display()
    );
    Ok(())
}

/// Prints `restored <file> to <db>` and one `kept <path>` line per moved file.
pub fn run_restore(config: &Path, args: RestoreArgs) -> anyhow::Result<()> {
    let db = store_path(config)?;
    let restored = restore(&db, &args.file, chrono::Utc::now())?;
    println!("restored {} to {}", args.file.display(), db.display());
    for kept in &restored.kept {
        println!("kept {}", kept.display());
    }
    Ok(())
}
