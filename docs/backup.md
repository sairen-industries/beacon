# Backup and restore

The database (`[store] path`, `/var/lib/beacon/beacon.db` in the container)
holds probe history and readings, each target's current state, analyst
signals and checkpoints, silences and heartbeat check-ins. **It does not hold your targets,
`[defaults]` or notifiers: those live in `beacon.toml`.** Back up
`beacon.toml` too (in the `beacon-config` volume or `./config` directory
under the [quick start](../README.md#quick-start)):
restoring the database alone brings back history, not the targets it
belongs to. Tokens and `BEACON__NOTIFIER__EMAIL__PASSWORD` live in the
environment, so keep a copy of those wherever you keep secrets.

## Back up

A backup is safe while BEACON runs. From the host:

```bash
docker exec <container> beacon backup /var/lib/beacon/backup-$(date -u +%Y%m%d).db
docker cp <container>:/var/lib/beacon/backup-$(date -u +%Y%m%d).db ./
```

(Under compose: `docker compose exec beacon beacon backup ...` and
`docker compose cp beacon:/var/lib/beacon/... ./`.)

`beacon backup` reads the database through a read-only connection and
writes a consistent snapshot of everything committed with SQLite's
`VACUUM INTO`, so it never blocks or writes the running daemon's database.
It checks the copy with `PRAGMA integrity_check` and prints
`backed up <db> to <file> (<n> bytes)`. It refuses, leaving no partial
file:

- a destination that already exists (`... already exists; a backup never
  overwrites a file`), so pick a new name each time;
- a database that does not exist (`no database at <db>`), rather than
  creating an empty one;
- a destination whose directory does not exist.

Copy the backup off the volume: a backup on the same disk as the database
does not survive losing that disk. The copy left in `/var/lib/beacon` is
then yours to delete; see "Deleting files on the volume" below.

## Restore

Restore needs BEACON stopped. Under compose, with the backup in `./backup.db`
(ensure it is readable by uid `65532`, especially on hosts with a strict
`umask 0077`):

```bash
chmod 644 ./backup.db
docker compose stop beacon
docker compose cp ./backup.db beacon:/var/lib/beacon/
docker compose run --rm beacon restore /var/lib/beacon/backup.db
docker compose start beacon
```

`beacon restore` checks the backup before it touches anything, and refuses
with the database untouched when:

- the file does not exist (`no database at <file>`);
- it is not a BEACON database (`<file> is not a BEACON database`): not
  SQLite at all, a SQLite file BEACON never wrote, or one whose tables do
  not match this version's;
- it fails `PRAGMA integrity_check` (`<file> failed its integrity check:
  ...`);
- it comes from a newer BEACON (`the backup is from a newer BEACON (schema
  vN); upgrade BEACON first`). A backup from an older BEACON is accepted and
  upgraded when BEACON next starts;
- BEACON is running on that database (`BEACON is running on <db>; stop it
  first`).

It then stages a checked copy beside the database, moves the current
database, and its `-wal` and `-shm` files if present, aside, and puts the
copy in place. It prints `restored <file> to <db>` and one `kept <path>`
line per file it moved aside. Restoring onto a fresh volume, with no
database yet, works too and keeps nothing. If the final step reports that
the restore "is in place ... but it may not survive a crash", the restore
did happen: do not run it again.

**Safety copies.** Nothing is deleted. Each file moved aside keeps its name
plus `.pre-restore-<UTC time>`, such as
`beacon.db.pre-restore-20260925T201741Z`. To go back, stop BEACON and
restore that file the same way. Delete the safety copies, and the
`backup.db` you copied in, once BEACON has run on the restored database and
you are satisfied with it. Retention never prunes them.

## Deleting files on the volume

The image has no shell, so remove files on the data volume from a
throwaway container that mounts it. Under compose the volume is named
`<project>_beacon-data` (`docker volume ls` lists it):

```bash
docker run --rm -v <project>_beacon-data:/data alpine \
  rm /data/backup.db /data/beacon.db.pre-restore-20260925T201741Z
```

## The lock file

While BEACON runs it holds an exclusive lock on `<db>.lock` beside the
database (`/var/lib/beacon/beacon.db.lock`). A second BEACON started on the
same database stops with `another BEACON is running on <db>`, and
`beacon restore` refuses as above. The operating system releases the lock
when the process exits, even after a crash, so a leftover `beacon.db.lock`
file never blocks a start: leave it in place. The lock is advisory: it
stops BEACON's own commands, not a file copied by hand, so never copy the
database files themselves while BEACON runs; use `beacon backup`.
