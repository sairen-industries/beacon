//! Schema versioning via `PRAGMA user_version`.
//!
//! Rationale: the mechanism is what is expensive to retrofit, so it was built
//! before BEACON had anything to migrate. v0 -> v1 discards a prototype
//! database; v1 -> v2 is the first rung that moves data, v2 -> v3 moves it
//! again the same way, v3 -> v4 turns each signal into a one-observation
//! episode and adds analyst checkpoints, v4 -> v5 adds downtime timestamps,
//! v5 -> v6 adds silences, v6 -> v7 adds the readiness heartbeat, v7 -> v8
//! adds recorded state changes, v8 -> v9 adds heartbeat check-ins, v9 -> v10
//! adds the cause verifier's tables, v10 -> v11 adds reminder times, v11 ->
//! v12 adds the recovery a check still owes, and every open ends with a
//! shape check so a wrong-shaped table is refused, never adopted.

use rusqlite::Connection;
use tracing::warn;

use crate::store::StoreError;

/// Current schema version. Bump when adding a step.
pub const CURRENT_VERSION: i64 = 12;

/// Schema at v1. Applied to a fresh or discarded database.
///
/// `probe_results` and `target_state` are keyed on the composite
/// `(target_id, plugin_id, metric_id)`: several metrics can watch one target,
/// and sharing a row would let them silently overwrite each other's verdicts.
/// `probe_samples` carries a probe's named numeric measurements and cascades
/// on delete so `prune` cannot leak orphaned rows. `signals` is a separate
/// table from `probe_results` so an advisory observation can never be
/// mistaken for a health verdict.
///
/// No `IF NOT EXISTS`: a leftover table of any shape must fail loudly at
/// `CREATE`, never be silently adopted (row 1.6). `apply` runs this only on a
/// database with no BEACON tables, since v0 databases are dropped first.
/// `verify_shape` then checks the result.
pub const SCHEMA_V1: &str = r#"
CREATE TABLE probe_results (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    metric_id  TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    outcome    TEXT    NOT NULL CHECK (outcome IN ('up','degraded','down')),
    status     INTEGER,
    reason     TEXT,
    latency_ms INTEGER
);

CREATE INDEX probe_results_key_at_idx
    ON probe_results(target_id, plugin_id, metric_id, at DESC);

CREATE TABLE probe_samples (
    probe_id INTEGER NOT NULL REFERENCES probe_results(id) ON DELETE CASCADE,
    name     TEXT    NOT NULL,
    value    REAL    NOT NULL,
    PRIMARY KEY (probe_id, name)
);

CREATE TABLE target_state (
    target_id             TEXT    NOT NULL,
    plugin_id             TEXT    NOT NULL,
    metric_id             TEXT    NOT NULL,
    state                 TEXT    NOT NULL CHECK (state IN ('unknown','up','degraded','down')),
    since                 INTEGER NOT NULL,
    consecutive_failures  INTEGER NOT NULL DEFAULT 0,
    consecutive_successes INTEGER NOT NULL DEFAULT 0,
    consecutive_latency_samples INTEGER NOT NULL DEFAULT 0,
    last_alert_at         INTEGER,
    last_alarm_attempt_at INTEGER,
    PRIMARY KEY (target_id, plugin_id, metric_id)
);

CREATE TABLE signals (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    analyst_id TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    severity   TEXT    NOT NULL CHECK (severity IN ('info','warning','critical')),
    summary    TEXT    NOT NULL,
    detail     TEXT
);

CREATE INDEX signals_target_at_idx
    ON signals(target_id, at DESC);
"#;

/// v1 -> v2: `probe_results.outcome` may be `'unmeasured'`, and `target_state`
/// tracks BEACON faults.
///
/// SQLite cannot alter a CHECK constraint, so `probe_results` is rebuilt
/// with SQLite's documented procedure (create, copy, drop, rename), keeping
/// every row's `id` so `probe_samples` rows still point at their probe.
/// Foreign keys must be OFF while this runs, or dropping the old table
/// cascade-deletes every sample; `apply` handles that outside the
/// transaction.
pub const MIGRATE_V1_TO_V2: &str = r#"
CREATE TABLE probe_results_v2 (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    metric_id  TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    outcome    TEXT    NOT NULL CHECK (outcome IN ('up','degraded','down','unmeasured')),
    status     INTEGER,
    reason     TEXT,
    latency_ms INTEGER
);
INSERT INTO probe_results_v2 (id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms)
    SELECT id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms FROM probe_results;
DROP TABLE probe_results;
ALTER TABLE probe_results_v2 RENAME TO probe_results;
CREATE INDEX probe_results_key_at_idx
    ON probe_results(target_id, plugin_id, metric_id, at DESC);

ALTER TABLE target_state ADD COLUMN consecutive_unmeasured INTEGER NOT NULL DEFAULT 0;
ALTER TABLE target_state ADD COLUMN fault_since INTEGER;
ALTER TABLE target_state ADD COLUMN last_fault_alert_at INTEGER;
ALTER TABLE target_state ADD COLUMN last_fault_attempt_at INTEGER;
"#;

/// v2 -> v3: `probe_results.outcome` may be `'skipped'` (a probe with no
/// response to measure).
///
/// The same rebuild as `MIGRATE_V1_TO_V2` (create, copy with ids, drop,
/// rename, recreate the index), for the same reason: SQLite cannot alter a
/// CHECK constraint. Foreign keys must be OFF while it runs, or dropping the
/// old table cascade-deletes every sample; `apply` handles that outside the
/// transaction. `target_state` is unchanged.
pub const MIGRATE_V2_TO_V3: &str = r#"
CREATE TABLE probe_results_v3 (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    metric_id  TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    outcome    TEXT    NOT NULL CHECK (outcome IN ('up','degraded','down','unmeasured','skipped')),
    status     INTEGER,
    reason     TEXT,
    latency_ms INTEGER
);
INSERT INTO probe_results_v3 (id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms)
    SELECT id, target_id, plugin_id, metric_id, at, outcome, status, reason, latency_ms FROM probe_results;
DROP TABLE probe_results;
ALTER TABLE probe_results_v3 RENAME TO probe_results;
CREATE INDEX probe_results_key_at_idx
    ON probe_results(target_id, plugin_id, metric_id, at DESC);
"#;

/// v3 -> v4: signals become episodes, and analysts get checkpoints.
///
/// A `signals` row is now an episode spanning `at` (its first signal) to
/// `last_at`, holding `count` signals (see `episode`). Every existing row
/// becomes an episode of one signal, so no history is lost. The episode
/// index finds an analyst's latest episode for a target without a scan.
/// `analyst_state` holds one checkpoint per (target, plugin, analyst):
/// `format` versions the analyst's own bytes, and `steps` is how many
/// samples it had learned from when saved. Plain `ALTER TABLE ... ADD
/// COLUMN` suffices: no CHECK constraint changes, so no table is rebuilt.
pub const MIGRATE_V3_TO_V4: &str = r#"
ALTER TABLE signals ADD COLUMN last_at INTEGER NOT NULL DEFAULT 0;
UPDATE signals SET last_at = at;
ALTER TABLE signals ADD COLUMN count INTEGER NOT NULL DEFAULT 1;
CREATE INDEX signals_episode_idx ON signals(target_id, plugin_id, analyst_id, last_at DESC);
CREATE TABLE analyst_state (
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    analyst_id TEXT    NOT NULL,
    format     INTEGER NOT NULL,
    state      BLOB    NOT NULL,
    steps      INTEGER NOT NULL,
    saved_at   INTEGER NOT NULL,
    PRIMARY KEY (target_id, plugin_id, analyst_id)
);
"#;

/// v4 -> v5: downtime timestamps. `streak_since` is when the current run of
/// failures or successes began; `outage_since` is when the last confirmed
/// outage began. Both NULL for existing rows: a key migrated mid-outage times
/// its recovery from `since` (see `notify::headline::outage`).
pub const MIGRATE_V4_TO_V5: &str = r#"
ALTER TABLE target_state ADD COLUMN streak_since INTEGER;
ALTER TABLE target_state ADD COLUMN outage_since INTEGER;
"#;

/// v5 -> v6: silences. `target_id` NULL covers every target. Rows are pruned
/// by `ends_at` with the rest of the history. Timestamps are epoch seconds
/// like every other column.
pub const MIGRATE_V5_TO_V6: &str = r#"
CREATE TABLE silences (
    id         INTEGER PRIMARY KEY,
    target_id  TEXT,
    starts_at  INTEGER NOT NULL,
    ends_at    INTEGER NOT NULL,
    reason     TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX silences_ends_at_idx ON silences(ends_at);
"#;

/// v6 -> v7: the readiness heartbeat, one row, overwritten by every ping.
pub const MIGRATE_V6_TO_V7: &str = r#"
CREATE TABLE heartbeat (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    at INTEGER NOT NULL
);
"#;

/// v7 -> v8: recorded state changes, one row per confirmed health change or
/// BEACON fault edge, from which incidents and the timeline are folded.
/// `from_state` and `to_state` are set on `state` rows and null on fault
/// rows; `reason` is a serialized `DownReason` on a change to Down and the
/// reason text on `fault_opened`. `at` is epoch seconds; same-second rows
/// order by `id`.
pub const MIGRATE_V7_TO_V8: &str = r#"
CREATE TABLE state_changes (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id  TEXT    NOT NULL,
    plugin_id  TEXT    NOT NULL,
    metric_id  TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    kind       TEXT    NOT NULL CHECK (kind IN ('state','fault_opened','fault_resolved')),
    from_state TEXT    CHECK (from_state IN ('unknown','up','degraded','down')),
    to_state   TEXT    CHECK (to_state IN ('unknown','up','degraded','down')),
    reason     TEXT
);
CREATE INDEX state_changes_at_idx ON state_changes(at);
CREATE INDEX state_changes_key_at_idx
    ON state_changes(target_id, plugin_id, metric_id, at);
"#;

/// v8 -> v9: heartbeat check-ins, one row per token ever seen, keyed by the
/// token's SHA-256 so the secret itself is never stored. Times are Unix
/// milliseconds, unlike every other column: a `/fail` then an OK retry in
/// the same second must still order. `prune` never touches this table.
pub const MIGRATE_V8_TO_V9: &str = r#"
CREATE TABLE checkins (
    token_hash   TEXT PRIMARY KEY,
    first_seen   INTEGER NOT NULL,
    last_ok_ms   INTEGER,
    last_fail_ms INTEGER,
    fail_reason  TEXT
);
"#;

/// v9 -> v10: the cause verifier's tables. Times are epoch seconds.
///
/// - `change_events`: what a change source saw around a scope item, stored
///   once per `(source, link)` so a task read on every diagnosis counts
///   once.
/// - `diagnosis_groups`: incidents that share one cause and one follow-up.
///   `followup_sent_at` is set once, atomically, so the follow-up goes out
///   at most once across a race or a restart.
/// - `diagnoses`: one row per incident and diagnoser; `verdict` is the
///   `Verdict` as JSON once `pending` is 0, and `delivered_to` the JSON
///   list of notifiers that accepted the incident's Down alert.
///
/// `prune` keeps all three as long as it keeps `state_changes`.
pub const MIGRATE_V9_TO_V10: &str = r#"
CREATE TABLE change_events (
    id      INTEGER PRIMARY KEY,
    at      INTEGER NOT NULL,
    source  TEXT NOT NULL,
    action  TEXT NOT NULL,
    actor   TEXT,
    summary TEXT NOT NULL,
    link    TEXT NOT NULL,
    scope   TEXT NOT NULL,
    UNIQUE (source, link)
);
CREATE INDEX change_events_scope_at ON change_events (scope, at);
CREATE TABLE diagnosis_groups (
    id               INTEGER PRIMARY KEY,
    target_id        TEXT NOT NULL,
    cause            TEXT NOT NULL,
    explained_by     INTEGER,
    opened_at        INTEGER NOT NULL,
    followup_sent_at INTEGER,
    answer           TEXT,
    answered_by      TEXT,
    answered_at      INTEGER
);
CREATE TABLE diagnoses (
    target_id    TEXT NOT NULL,
    plugin_id    TEXT NOT NULL,
    metric_id    TEXT NOT NULL,
    started_at   INTEGER NOT NULL,
    diagnoser    TEXT NOT NULL,
    pending      INTEGER NOT NULL,
    verdict      TEXT,
    group_id     INTEGER,
    delivered_to TEXT NOT NULL DEFAULT '[]',
    detected_at  INTEGER NOT NULL,
    PRIMARY KEY (target_id, plugin_id, metric_id, started_at, diagnoser)
);
"#;

/// v10 -> v11: reminder times. Both NULL for existing rows: a check that
/// is Down when it migrates has never been reminded about.
pub const MIGRATE_V10_TO_V11: &str = r#"
ALTER TABLE target_state ADD COLUMN last_reminder_at INTEGER;
ALTER TABLE target_state ADD COLUMN last_reminder_attempt_at INTEGER;
"#;

/// v11 -> v12: the recovery a check still owes. All NULL for existing
/// rows: nothing is owed for a recovery sent before the upgrade.
pub const MIGRATE_V11_TO_V12: &str = r#"
ALTER TABLE target_state ADD COLUMN owed_recovery_at INTEGER;
ALTER TABLE target_state ADD COLUMN owed_recovery_down_since INTEGER;
ALTER TABLE target_state ADD COLUMN owed_recovery_ended_at INTEGER;
ALTER TABLE target_state ADD COLUMN owed_recovery_attempt_at INTEGER;
"#;

/// Every table and the columns this build reads and writes.
const EXPECTED_SHAPE: &[(&str, &[&str])] = &[
    (
        "probe_results",
        &[
            "id",
            "target_id",
            "plugin_id",
            "metric_id",
            "at",
            "outcome",
            "status",
            "reason",
            "latency_ms",
        ],
    ),
    ("probe_samples", &["probe_id", "name", "value"]),
    (
        "target_state",
        &[
            "target_id",
            "plugin_id",
            "metric_id",
            "state",
            "since",
            "consecutive_failures",
            "consecutive_successes",
            "consecutive_latency_samples",
            "last_alert_at",
            "last_alarm_attempt_at",
            "consecutive_unmeasured",
            "fault_since",
            "last_fault_alert_at",
            "last_fault_attempt_at",
            "streak_since",
            "outage_since",
            "last_reminder_at",
            "last_reminder_attempt_at",
            "owed_recovery_at",
            "owed_recovery_down_since",
            "owed_recovery_ended_at",
            "owed_recovery_attempt_at",
        ],
    ),
    (
        "signals",
        &[
            "id",
            "target_id",
            "plugin_id",
            "analyst_id",
            "at",
            "severity",
            "summary",
            "detail",
            "last_at",
            "count",
        ],
    ),
    (
        "analyst_state",
        &[
            "target_id",
            "plugin_id",
            "analyst_id",
            "format",
            "state",
            "steps",
            "saved_at",
        ],
    ),
    (
        "silences",
        &[
            "id",
            "target_id",
            "starts_at",
            "ends_at",
            "reason",
            "created_at",
        ],
    ),
    ("heartbeat", &["id", "at"]),
    (
        "state_changes",
        &[
            "id",
            "target_id",
            "plugin_id",
            "metric_id",
            "at",
            "kind",
            "from_state",
            "to_state",
            "reason",
        ],
    ),
    (
        "checkins",
        &[
            "token_hash",
            "first_seen",
            "last_ok_ms",
            "last_fail_ms",
            "fail_reason",
        ],
    ),
    (
        "change_events",
        &[
            "id", "at", "source", "action", "actor", "summary", "link", "scope",
        ],
    ),
    (
        "diagnosis_groups",
        &[
            "id",
            "target_id",
            "cause",
            "explained_by",
            "opened_at",
            "followup_sent_at",
            "answer",
            "answered_by",
            "answered_at",
        ],
    ),
    (
        "diagnoses",
        &[
            "target_id",
            "plugin_id",
            "metric_id",
            "started_at",
            "diagnoser",
            "pending",
            "verdict",
            "group_id",
            "delivered_to",
            "detected_at",
        ],
    ),
];

/// Refuse a database whose tables are not the shape this build expects.
///
/// Rationale (row 1.6): a migration that silently adopted a wrong-shaped
/// table would surface later as a failed query deep in the probe path, or
/// worse, as silently missing data. Checked on every open, current or
/// migrated, so the failure is loud and names the table.
pub fn verify_shape(conn: &Connection) -> Result<(), StoreError> {
    for (table, columns) in EXPECTED_SHAPE {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info(?1)")
            .map_err(|e| StoreError::Corrupt((*table).into(), e.to_string()))?;
        let present: Vec<String> = stmt
            .query_map([table], |row| row.get(0))
            .and_then(|rows| rows.collect())
            .map_err(|e| StoreError::Corrupt((*table).into(), e.to_string()))?;
        if present.is_empty() {
            return Err(StoreError::Corrupt(
                (*table).into(),
                "table is missing".into(),
            ));
        }
        let missing: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|c| !present.iter().any(|p| p == c))
            .collect();
        if !missing.is_empty() {
            return Err(StoreError::Corrupt(
                (*table).into(),
                format!("missing columns: {}", missing.join(", ")),
            ));
        }
    }
    let sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'probe_results'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| StoreError::Corrupt("probe_results".into(), e.to_string()))?;
    if !sql.contains("'unmeasured'") {
        return Err(StoreError::Corrupt(
            "probe_results".into(),
            "outcome CHECK does not allow 'unmeasured'".into(),
        ));
    }
    if !sql.contains("'skipped'") {
        return Err(StoreError::Corrupt(
            "probe_results".into(),
            "outcome CHECK does not allow 'skipped'".into(),
        ));
    }
    Ok(())
}

/// Bring a database up to `CURRENT_VERSION`, then verify its shape.
///
/// Idempotent: opening an already-current database migrates nothing. The
/// rungs run in one transaction so a failure partway through never leaves a
/// database at an intermediate, undeclared version.
pub fn apply(conn: &Connection) -> Result<(), StoreError> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| StoreError::Open("user_version".into(), e.to_string()))?;

    if version > CURRENT_VERSION {
        return Err(StoreError::Open(
            "database".into(),
            format!("database is at schema v{version}, newer than this build's v{CURRENT_VERSION}; upgrade BEACON"),
        ));
    }

    if version < CURRENT_VERSION {
        // The v1 -> v2 and v2 -> v3 rungs rebuild a parent table, which needs
        // foreign keys OFF. The pragma is a no-op inside a transaction, so it
        // is switched here, outside it, and restored whether or not the
        // migration worked.
        conn.pragma_update(None, "foreign_keys", false)
            .map_err(|e| StoreError::Open("foreign_keys off".into(), e.to_string()))?;
        let migrated = migrate(conn, version);
        let restored = conn
            .pragma_update(None, "foreign_keys", true)
            .map_err(|e| StoreError::Open("foreign_keys on".into(), e.to_string()));
        migrated?;
        restored?;
    }

    verify_shape(conn)
}

/// Run every rung from `version` to `CURRENT_VERSION` in one transaction.
fn migrate(conn: &Connection, version: i64) -> Result<(), StoreError> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| StoreError::Open("transaction".into(), e.to_string()))?;

    if version == 0 {
        let tables: i64 = tx
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0))
            .map_err(|e| StoreError::Open("inspect v0".into(), e.to_string()))?;
        if tables > 0 {
            // BEACON is a prototype with no deployments worth preserving. Say
            // so loudly rather than silently dropping data.
            warn!(
                "discarding an incompatible prototype database (schema v0); \
                 history is not preserved because BEACON has no released schema yet"
            );
        }
        // Every v1-owned table is dropped unconditionally rather than probed
        // for a v0-shaped column: a v0 database has nothing worth preserving
        // by definition, so there is no reason to detect *which* v0 tables
        // exist. Detecting only `target_state` previously let a v0-shaped
        // `probe_results` slip through when `target_state` happened to be
        // absent, leaving `CREATE TABLE IF NOT EXISTS` to silently no-op
        // against the wrong-shaped table. Dropping unconditionally removes
        // that whole class of bug, here and for every future rung.
        tx.execute_batch(
            "DROP INDEX IF EXISTS probe_results_key_at_idx;
             DROP INDEX IF EXISTS signals_target_at_idx;
             DROP INDEX IF EXISTS signals_episode_idx;
             DROP INDEX IF EXISTS silences_ends_at_idx;
             DROP INDEX IF EXISTS state_changes_at_idx;
             DROP INDEX IF EXISTS state_changes_key_at_idx;
             DROP INDEX IF EXISTS change_events_scope_at;
             DROP TABLE IF EXISTS probe_samples;
             DROP TABLE IF EXISTS probe_results;
             DROP TABLE IF EXISTS target_state;
             DROP TABLE IF EXISTS signals;
             DROP TABLE IF EXISTS analyst_state;
             DROP TABLE IF EXISTS silences;
             DROP TABLE IF EXISTS heartbeat;
             DROP TABLE IF EXISTS state_changes;
             DROP TABLE IF EXISTS checkins;
             DROP TABLE IF EXISTS change_events;
             DROP TABLE IF EXISTS diagnosis_groups;
             DROP TABLE IF EXISTS diagnoses;",
        )
        .map_err(|e| StoreError::Open("drop v0".into(), e.to_string()))?;
        tx.execute_batch(SCHEMA_V1)
            .map_err(|e| StoreError::Open("schema v1".into(), e.to_string()))?;
    }
    if version < 2 {
        tx.execute_batch(MIGRATE_V1_TO_V2)
            .map_err(|e| StoreError::Open("migrate v1 to v2".into(), e.to_string()))?;
    }
    if version < 3 {
        tx.execute_batch(MIGRATE_V2_TO_V3)
            .map_err(|e| StoreError::Open("migrate v2 to v3".into(), e.to_string()))?;
    }
    if version < 4 {
        tx.execute_batch(MIGRATE_V3_TO_V4)
            .map_err(|e| StoreError::Open("migrate v3 to v4".into(), e.to_string()))?;
    }
    if version < 5 {
        tx.execute_batch(MIGRATE_V4_TO_V5)
            .map_err(|e| StoreError::Open("migrate v4 to v5".into(), e.to_string()))?;
    }
    if version < 6 {
        tx.execute_batch(MIGRATE_V5_TO_V6)
            .map_err(|e| StoreError::Open("migrate v5 to v6".into(), e.to_string()))?;
    }
    if version < 7 {
        tx.execute_batch(MIGRATE_V6_TO_V7)
            .map_err(|e| StoreError::Open("migrate v6 to v7".into(), e.to_string()))?;
    }
    if version < 8 {
        tx.execute_batch(MIGRATE_V7_TO_V8)
            .map_err(|e| StoreError::Open("migrate v7 to v8".into(), e.to_string()))?;
    }
    if version < 9 {
        tx.execute_batch(MIGRATE_V8_TO_V9)
            .map_err(|e| StoreError::Open("migrate v8 to v9".into(), e.to_string()))?;
    }
    if version < 10 {
        tx.execute_batch(MIGRATE_V9_TO_V10)
            .map_err(|e| StoreError::Open("migrate v9 to v10".into(), e.to_string()))?;
    }
    if version < 11 {
        tx.execute_batch(MIGRATE_V10_TO_V11)
            .map_err(|e| StoreError::Open("migrate v10 to v11".into(), e.to_string()))?;
    }
    if version < 12 {
        tx.execute_batch(MIGRATE_V11_TO_V12)
            .map_err(|e| StoreError::Open("migrate v11 to v12".into(), e.to_string()))?;
    }

    let violations: i64 = tx
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .map_err(|e| StoreError::Open("foreign_key_check".into(), e.to_string()))?;
    if violations > 0 {
        return Err(StoreError::Corrupt(
            "migration".into(),
            format!("{violations} foreign key violation(s) after migrating; nothing was committed"),
        ));
    }

    tx.pragma_update(None, "user_version", CURRENT_VERSION)
        .map_err(|e| StoreError::Open("set user_version".into(), e.to_string()))?;
    tx.commit()
        .map_err(|e| StoreError::Open("commit".into(), e.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn apply_is_idempotent_on_an_already_current_database() {
        let conn = Connection::open_in_memory().unwrap();
        apply(&conn).unwrap();
        // A second call must be a no-op, not an error and not a re-drop.
        apply(&conn).unwrap();

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_VERSION);
    }

    #[test]
    fn a_database_newer_than_this_build_errors_clearly() {
        let conn = Connection::open_in_memory().unwrap();
        apply(&conn).unwrap();
        conn.pragma_update(None, "user_version", CURRENT_VERSION + 1)
            .unwrap();

        let err = apply(&conn).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("newer"),
            "error should explain the version mismatch: {msg}"
        );
    }
}
