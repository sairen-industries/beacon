//! Backup, checked restore, and the daemon lock (row 7.8).
//!
//! Rationale: the whole history lives in one SQLite file in WAL mode, so a
//! plain file copy taken while the daemon writes can be torn. `backup` uses
//! `VACUUM INTO` from a read-only connection, which snapshots committed data
//! without the lock and never writes the live database. `restore` checks a
//! backup before touching anything, takes the same lock the daemon holds so
//! it can never swap a file under a running BEACON, and moves what it
//! replaces aside rather than deleting it.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::store::migrate::{verify_shape, CURRENT_VERSION};

/// Why a backup, a restore or the daemon lock failed.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The destination is already there; a backup never overwrites.
    #[error("{0} already exists; a backup never overwrites a file")]
    DestinationExists(PathBuf),
    /// The database (or the backup to restore) does not exist.
    #[error("no database at {0}")]
    NoDatabase(PathBuf),
    /// Another process holds the daemon lock on this database.
    #[error("BEACON is running on {0}; stop it first")]
    Locked(PathBuf),
    /// The file is not a SQLite database, or not one BEACON wrote.
    #[error("{0} is not a BEACON database")]
    NotBeacon(PathBuf),
    /// The backup's schema is newer than this build understands.
    #[error("the backup is from a newer BEACON (schema v{0}); upgrade BEACON first")]
    Newer(i64),
    /// `PRAGMA integrity_check` did not answer `ok`.
    #[error("{path} failed its integrity check: {detail}")]
    Integrity {
        /// The file that failed.
        path: PathBuf,
        /// What the check reported.
        detail: String,
    },
    /// Any other filesystem or SQLite failure.
    #[error("{context}: {detail}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        detail: String,
    },
}

/// An `Io` error: what was being done, and the failure.
fn io_err(context: impl Into<String>, e: impl std::fmt::Display) -> BackupError {
    BackupError::Io {
        context: context.into(),
        detail: e.to_string(),
    }
}

/// Exclusive advisory lock on `<db>.lock`, held for as long as this lives.
///
/// Advisory: it stops BEACON's own processes (a second daemon, a
/// `beacon restore`), not an operator copying files by hand.
pub struct DaemonLock {
    // Never read: closing the file is what releases the lock.
    _file: File,
}

impl DaemonLock {
    /// `<db file name>.lock` beside the database.
    pub fn path_for(db: &Path) -> PathBuf {
        with_suffix(db, ".lock")
    }

    /// Create the database's directory and the lock file if needed, then
    /// `File::try_lock`; `Err(Locked(db))` if another process holds it.
    pub fn acquire(db: &Path) -> Result<Self, BackupError> {
        let parent = parent_dir(db);
        std::fs::create_dir_all(parent)
            .map_err(|e| io_err(format!("creating {}", parent.display()), e))?;
        let path = Self::path_for(db);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| io_err(format!("opening {}", path.display()), e))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(BackupError::Locked(db.to_path_buf())),
            Err(TryLockError::Error(e)) => Err(io_err(format!("locking {}", path.display()), e)),
        }
    }
}

/// `VACUUM INTO dest` from a read-only connection; integrity-check the
/// result. Returns the backup's size in bytes.
pub fn backup(db: &Path, dest: &Path) -> Result<u64, BackupError> {
    backup_racing(db, dest, || {})
}

/// `backup`, running `race` after its up-front checks and before it
/// writes, as another process creating `dest` in that gap would.
#[cfg(any(test, feature = "test-util"))]
pub fn backup_racing_for_test(
    db: &Path,
    dest: &Path,
    race: impl FnOnce(),
) -> Result<u64, BackupError> {
    backup_racing(db, dest, race)
}

fn backup_racing(db: &Path, dest: &Path, race: impl FnOnce()) -> Result<u64, BackupError> {
    sqlite_path(dest)?;
    // `symlink_metadata`, not `exists`: a dangling symlink is still
    // something a backup must not write through.
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(BackupError::DestinationExists(dest.to_path_buf()));
    }
    if !db.exists() {
        return Err(BackupError::NoDatabase(db.to_path_buf()));
    }
    race();
    // The check above only gives the early, clear error. `create_new` is
    // the claim: it fails if anything (a dangling symlink included) appeared
    // since, so the file removed on failure below is always this call's.
    // `VACUUM INTO` accepts an empty target.
    match OpenOptions::new().write(true).create_new(true).open(dest) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(BackupError::DestinationExists(dest.to_path_buf()));
        }
        Err(e) => return Err(io_err(format!("creating {}", dest.display()), e)),
    }
    let written = write_backup(db, dest);
    if written.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    written
}

fn write_backup(db: &Path, dest: &Path) -> Result<u64, BackupError> {
    let conn =
        open_read_only(db).map_err(|e| io_err(format!("opening {} read-only", db.display()), e))?;
    conn.execute("VACUUM INTO ?1", [sqlite_path(dest)?])
        .map_err(|e| io_err(format!("writing the backup to {}", dest.display()), e))?;
    drop(conn);

    let check = open_read_only(dest)
        .and_then(|c| integrity(&c))
        .map_err(|e| io_err(format!("checking {}", dest.display()), e))?;
    if check != "ok" {
        return Err(BackupError::Integrity {
            path: dest.to_path_buf(),
            detail: check,
        });
    }
    std::fs::metadata(dest)
        .map(|m| m.len())
        .map_err(|e| io_err(format!("reading the size of {}", dest.display()), e))
}

/// What `restore` did.
pub struct Restored {
    /// The files moved aside, each renamed to `<name>.pre-restore-<stamp>`.
    pub kept: Vec<PathBuf>,
}

/// Check `src`, take the lock, and swap a checked snapshot of `src` (its
/// `-wal` folded in) in as `db`. `now` names the safety copies
/// (`%Y%m%dT%H%M%SZ`).
///
/// The live database is untouched until the backup has been checked, the
/// lock taken and the snapshot staged, checked and synced beside it; a
/// failure before the swap removes the staged copy.
pub fn restore(db: &Path, src: &Path, now: DateTime<Utc>) -> Result<Restored, BackupError> {
    restore_then(db, src, now, || {})
}

/// `restore`, running `after_swap` once the backup is in place and before
/// the directory is synced, so a test can make that sync fail.
#[cfg(any(test, feature = "test-util"))]
pub fn restore_after_swap_for_test(
    db: &Path,
    src: &Path,
    now: DateTime<Utc>,
    after_swap: impl FnOnce(),
) -> Result<Restored, BackupError> {
    restore_then(db, src, now, after_swap)
}

fn restore_then(
    db: &Path,
    src: &Path,
    now: DateTime<Utc>,
    after_swap: impl FnOnce(),
) -> Result<Restored, BackupError> {
    let restoring = with_suffix(db, ".restoring");
    sqlite_path(&restoring)?;
    check_backup(src)?;
    let _lock = DaemonLock::acquire(db)?;
    let parent = parent_dir(db);

    if let Err(e) = stage(src, &restoring, parent) {
        let _ = std::fs::remove_file(&restoring);
        return Err(e);
    }

    let stamp = format!(".pre-restore-{}", now.format("%Y%m%dT%H%M%SZ"));
    let moves: Vec<(PathBuf, PathBuf)> = [
        db.to_path_buf(),
        with_suffix(db, "-wal"),
        with_suffix(db, "-shm"),
    ]
    .into_iter()
    .filter(|p| std::fs::symlink_metadata(p).is_ok())
    .map(|p| {
        let kept = with_suffix(&p, &stamp);
        (p, kept)
    })
    .collect();
    // Checked before anything moves: a rename onto an earlier safety copy
    // (two restores in one second) would delete it.
    if let Some((_, taken)) = moves
        .iter()
        .find(|(_, kept)| std::fs::symlink_metadata(kept).is_ok())
    {
        let _ = std::fs::remove_file(&restoring);
        return Err(BackupError::Io {
            context: format!("keeping the current database as {}", taken.display()),
            detail: "a file with that name already exists".into(),
        });
    }

    let mut kept = Vec::with_capacity(moves.len());
    for (from, to) in &moves {
        if let Err(e) = std::fs::rename(from, to) {
            undo(&kept, &moves, &restoring);
            return Err(io_err(format!("moving {} aside", from.display()), e));
        }
        kept.push(to.clone());
    }
    if let Err(e) = std::fs::rename(&restoring, db) {
        undo(&kept, &moves, &restoring);
        return Err(io_err(
            format!("moving the restored database to {}", db.display()),
            e,
        ));
    }
    after_swap();
    // The swap is done: an error from here must not read as a failed
    // restore, or the operator retries onto a database already in place.
    if let Err(e) = sync_dir(parent) {
        let replaced = if kept.is_empty() {
            "nothing was replaced".to_string()
        } else {
            let names: Vec<String> = kept.iter().map(|p| p.display().to_string()).collect();
            format!("the replaced files are kept as {}", names.join(", "))
        };
        return Err(io_err(
            format!(
                "the restore is in place at {} and {replaced}, but it may not survive a crash",
                db.display()
            ),
            e,
        ));
    }
    Ok(Restored { kept })
}

/// Put back what a failed swap already moved aside, newest first, and
/// remove the staged copy, so the live database is as it was.
fn undo(kept: &[PathBuf], moves: &[(PathBuf, PathBuf)], restoring: &Path) {
    for (from, to) in moves.iter().take(kept.len()).rev() {
        let _ = std::fs::rename(to, from);
    }
    let _ = std::fs::remove_file(restoring);
}

/// Step 1 of `restore`: `src` is a sound BEACON database this build can
/// open, read without writing it.
fn check_backup(src: &Path) -> Result<(), BackupError> {
    if !src.exists() {
        return Err(BackupError::NoDatabase(src.to_path_buf()));
    }
    let failed = |what: &str, e: rusqlite::Error| {
        if e.sqlite_error_code() == Some(ErrorCode::NotADatabase) {
            BackupError::NotBeacon(src.to_path_buf())
        } else {
            BackupError::Integrity {
                path: src.to_path_buf(),
                detail: format!("{what}: {e}"),
            }
        }
    };
    let conn = open_read_only(src).map_err(|e| failed("opening", e))?;
    let check = integrity(&conn).map_err(|e| failed("integrity_check", e))?;
    if check != "ok" {
        return Err(BackupError::Integrity {
            path: src.to_path_buf(),
            detail: check,
        });
    }
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| failed("user_version", e))?;
    if version <= 0 {
        return Err(BackupError::NotBeacon(src.to_path_buf()));
    }
    if version > CURRENT_VERSION {
        return Err(BackupError::Newer(version));
    }
    // An older schema is migrated by the daemon's next start, which checks
    // its shape then; only a current one can be checked here.
    if version == CURRENT_VERSION && verify_shape(&conn).is_err() {
        return Err(BackupError::NotBeacon(src.to_path_buf()));
    }
    Ok(())
}

/// Step 3 of `restore`: snapshot `src` into `restoring`, check the
/// snapshot, and make it durable.
///
/// `VACUUM INTO`, not a file copy: SQLite reads `src` together with any
/// `-wal` beside it (a copied live volume carries one), and a copy of the
/// main file alone would install a database without the rows the check
/// just read. The snapshot is checked again because it, not `src`, is what
/// gets installed.
fn stage(src: &Path, restoring: &Path, parent: &Path) -> Result<(), BackupError> {
    // Left by a restore that crashed; the caller holds the lock, so no
    // other restore is using it, and `VACUUM INTO` needs an empty target.
    match std::fs::remove_file(restoring) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(format!("removing {}", restoring.display()), e)),
    }
    let context = || format!("copying {} to {}", src.display(), restoring.display());
    let conn = open_read_only(src).map_err(|e| io_err(context(), e))?;
    conn.execute("VACUUM INTO ?1", [sqlite_path(restoring)?])
        .map_err(|e| io_err(context(), e))?;
    drop(conn);
    check_backup(restoring)?;
    File::open(restoring)
        .and_then(|f| f.sync_all())
        .map_err(|e| io_err(format!("syncing {}", restoring.display()), e))?;
    sync_dir(parent)
}

/// `path` as the text `VACUUM INTO` takes, or an `Io` error naming it.
///
/// Never a lossy conversion: that would write to a different file than the
/// one checked afterwards, and an empty file claimed by `backup` passes
/// `integrity_check`. Linux accepts file names that are not UTF-8.
fn sqlite_path(path: &Path) -> Result<&str, BackupError> {
    path.to_str().ok_or_else(|| BackupError::Io {
        context: format!("using {} as a SQLite path", path.display()),
        detail: "the path is not valid UTF-8".into(),
    })
}

/// fsync a directory, so a rename or a new file in it survives a crash.
fn sync_dir(dir: &Path) -> Result<(), BackupError> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| io_err(format!("syncing {}", dir.display()), e))
}

fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    Ok(conn)
}

/// `PRAGMA integrity_check`'s rows joined: exactly `"ok"` when sound.
fn integrity(conn: &Connection) -> rusqlite::Result<String> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let lines = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(lines.join("; "))
}

/// The directory holding `path`; `.` for a bare file name.
fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// `path` with `suffix` appended to its file name. Never `with_extension`,
/// which would replace `.db`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}
