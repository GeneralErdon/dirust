//! Journal schema and migrations (tracked with `PRAGMA user_version`).

use rusqlite::{Connection, TransactionBehavior};

use super::JournalError;

/// Schema version written by this build.
pub const SCHEMA_VERSION: i64 = 3;

const V1: &str = "
CREATE TABLE operations (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    created_at_ns INTEGER NOT NULL,
    status TEXT NOT NULL,
    roots_json TEXT NOT NULL,
    dest_json TEXT,
    undo_of INTEGER REFERENCES operations(id),
    undone_by INTEGER REFERENCES operations(id)
);
CREATE TABLE actions (
    id INTEGER PRIMARY KEY,
    operation_id INTEGER NOT NULL REFERENCES operations(id),
    seq INTEGER NOT NULL,
    action_json TEXT NOT NULL,
    status TEXT NOT NULL,
    after_size INTEGER,
    after_mtime_ns INTEGER,
    reason TEXT,
    UNIQUE(operation_id, seq)
);
CREATE INDEX actions_status ON actions(status);
CREATE INDEX operations_undo_of ON operations(undo_of);
";

/// v2 (M2b): files placed by hand, by encoded target path. One row per
/// operation, so undoing a later placement leaves the earlier one.
const V2: &str = "
CREATE TABLE pins (
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    operation_id INTEGER NOT NULL REFERENCES operations(id),
    PRIMARY KEY (path, operation_id)
);
CREATE INDEX pins_operation ON pins(operation_id);
";

/// v3: permission bits of a removed folder, so undo brings it back as private
/// as it was.
const V3: &str = "ALTER TABLE actions ADD COLUMN dir_mode INTEGER;";

/// Read the schema version.
pub fn version(conn: &Connection) -> Result<i64, JournalError> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Bring the schema up to [`SCHEMA_VERSION`] inside one immediate transaction,
/// re-reading the version inside it so concurrent openers don't race.
pub fn migrate(conn: &mut Connection) -> Result<(), JournalError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = version(&tx)?;
    if current > SCHEMA_VERSION {
        return Err(JournalError::TooNew(current));
    }
    if current < 1 {
        tx.execute_batch(V1)?;
    }
    if current < 2 {
        tx.execute_batch(V2)?;
    }
    if current < 3 {
        tx.execute_batch(V3)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}
