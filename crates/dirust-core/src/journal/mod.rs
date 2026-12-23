//! SQLite write-ahead journal: every action is recorded as `pending` before it
//! touches disk, then marked `done`, `failed` or `skipped`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::fsops::{EntryKind, FileSystem};
use crate::pathcodec::{DecodedPath, EncodedPath};
use crate::paths::is_within;
use crate::pins::Pins;
use crate::plan::{Action, FileStamp, OperationKind, Plan};

pub mod lock;
pub mod reconcile;
mod schema;

/// Journal row id of an operation.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(transparent)]
pub struct OperationId(pub i64);

/// Journal row id of an action.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct ActionId(pub i64);

/// Lifecycle of an operation.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    /// Being applied (or crashed while being applied).
    Running,
    /// Every action succeeded.
    Completed,
    /// Some actions were skipped or failed.
    Partial,
    /// Stopped early (a `CreateDir` failed, or a crash).
    Stopped,
    /// Cancelled by the user.
    Cancelled,
}

/// Lifecycle of an action.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    /// Recorded, disk change may or may not have happened.
    Pending,
    /// Applied.
    Done,
    /// Attempted and failed.
    Failed,
    /// Not attempted (conflict, already in place…).
    Skipped,
    /// Cannot be reversed (deleted, trash emptied).
    Unrecoverable,
}

macro_rules! text_enum {
    ($ty:ty { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $ty {
            /// Stable snake_case name, as stored in the journal.
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum!(OperationStatus { Running => "running", Completed => "completed", Partial => "partial", Stopped => "stopped", Cancelled => "cancelled" });
text_enum!(ActionStatus { Pending => "pending", Done => "done", Failed => "failed", Skipped => "skipped", Unrecoverable => "unrecoverable" });

/// One journaled operation.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OperationRecord {
    /// Row id.
    pub id: OperationId,
    /// Command that produced it.
    pub kind: OperationKind,
    /// Creation time, ns since the Unix epoch.
    pub created_at_ns: i64,
    /// Current status.
    pub status: OperationStatus,
    /// Roots of the plan.
    #[serde(with = "crate::pathcodec::serde_vec_path")]
    pub roots: Vec<PathBuf>,
    /// Destination of the plan.
    #[serde(with = "crate::pathcodec::serde_opt_path")]
    pub dest: Option<PathBuf>,
    /// For undo operations: the operation reversed.
    pub undo_of: Option<OperationId>,
    /// The undo operation that fully reversed this one.
    pub undone_by: Option<OperationId>,
    /// Number of journaled actions.
    pub action_count: usize,
}

/// One journaled action.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ActionRecord {
    /// Row id.
    pub id: ActionId,
    /// Owning operation.
    pub operation: OperationId,
    /// Position in the plan.
    pub seq: u32,
    /// The action itself.
    pub action: Action,
    /// Current status.
    pub status: ActionStatus,
    /// Stamp of the target after a successful move.
    pub after: Option<FileStamp>,
    /// Why it was skipped or failed.
    pub reason: Option<String>,
}

/// Journal failures. Any of them stops an apply immediately.
#[derive(thiserror::Error, Debug)]
pub enum JournalError {
    /// Cannot open or write (locked, corrupted, read-only, not a database).
    #[error("journal unavailable: {0}")]
    Unavailable(String),
    /// Written by a newer dirust.
    #[error("journal schema is newer than this dirust ({0})")]
    TooNew(i64),
    /// Other SQLite error.
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    /// A stored value could not be decoded.
    #[error(transparent)]
    Codec(#[from] serde_json::Error),
}

/// Handle to the journal database.
#[derive(Debug)]
pub struct Journal {
    conn: Connection,
    /// Schema version of the open database (below 2: no pins table).
    schema: i64,
    /// The database file as opened, to detect it being removed or replaced.
    identity: Option<FileIdentity>,
    #[cfg(feature = "test-util")]
    write_budget: Option<usize>,
}

/// Which file a path pointed to when the journal was opened.
#[derive(Debug)]
struct FileIdentity {
    path: PathBuf,
    #[cfg(unix)]
    dev_ino: (u64, u64),
}

impl FileIdentity {
    #[cfg(unix)]
    fn of(path: &Path) -> std::io::Result<FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        Ok(FileIdentity {
            path: path.to_path_buf(),
            dev_ino: (meta.dev(), meta.ino()),
        })
    }

    /// Off Unix, an open SQLite file cannot be deleted; only presence is checked.
    #[cfg(not(unix))]
    fn of(path: &Path) -> std::io::Result<FileIdentity> {
        std::fs::metadata(path)?;
        Ok(FileIdentity {
            path: path.to_path_buf(),
        })
    }

    #[cfg(unix)]
    fn still_same(&self) -> bool {
        FileIdentity::of(&self.path).is_ok_and(|now| now.dev_ino == self.dev_ino)
    }

    #[cfg(not(unix))]
    fn still_same(&self) -> bool {
        FileIdentity::of(&self.path).is_ok()
    }
}

fn unavailable_on_open(err: JournalError) -> JournalError {
    match err {
        JournalError::Sql(rusqlite::Error::SqliteFailure(ref e, _))
            if matches!(
                e.code,
                ErrorCode::NotADatabase
                    | ErrorCode::DatabaseCorrupt
                    | ErrorCode::CannotOpen
                    | ErrorCode::PermissionDenied
                    | ErrorCode::ReadOnly
                    | ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::SystemIoFailure
            ) =>
        {
            JournalError::Unavailable(err.to_string())
        }
        other => other,
    }
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

/// One row of the pins table; `key` is the path as stored.
struct PinRow {
    key: String,
    path: PathBuf,
    stamp: FileStamp,
    operation: i64,
}

fn json_err(e: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(e))
}

fn from_json_col<T: serde::de::DeserializeOwned>(idx: usize, text: &str) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn bad_text(idx: usize, text: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        format!("unexpected value {text:?}").into(),
    )
}

/// Path-only identity of an action (stamps ignored), used to match reversals.
#[derive(PartialEq, Eq)]
enum ActionKey<'a> {
    CreateDir(&'a Path),
    Move(&'a Path, &'a Path),
    RemoveDir(&'a Path),
    Pin(&'a Path),
}

fn key(action: &Action) -> ActionKey<'_> {
    match action {
        Action::CreateDir { path } => ActionKey::CreateDir(path),
        Action::Move { from, to, .. } => ActionKey::Move(from, to),
        Action::RemoveEmptyDir { path } => ActionKey::RemoveDir(path),
        Action::Pin { path, .. } => ActionKey::Pin(path),
    }
}

fn inverse_key(action: &Action) -> ActionKey<'_> {
    match action {
        Action::CreateDir { path } => ActionKey::RemoveDir(path),
        Action::Move { from, to, .. } => ActionKey::Move(to, from),
        Action::RemoveEmptyDir { path } => ActionKey::CreateDir(path),
        Action::Pin { path, .. } => ActionKey::Pin(path),
    }
}

const OPERATION_COLUMNS: &str = "o.id, o.kind, o.created_at_ns, o.status, o.roots_json, o.dest_json, o.undo_of, o.undone_by, \
     (SELECT COUNT(*) FROM actions a WHERE a.operation_id = o.id)";

const ACTION_COLUMNS: &str =
    "id, operation_id, seq, action_json, status, after_size, after_mtime_ns, reason";

fn operation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperationRecord> {
    let kind_text: String = row.get(1)?;
    let status_text: String = row.get(3)?;
    let roots_text: String = row.get(4)?;
    let dest_text: Option<String> = row.get(5)?;
    let roots: Vec<DecodedPath> = from_json_col(4, &roots_text)?;
    let dest: Option<DecodedPath> = dest_text
        .as_deref()
        .map(|t| from_json_col(5, t))
        .transpose()?;
    let count: i64 = row.get(8)?;
    Ok(OperationRecord {
        id: OperationId(row.get(0)?),
        kind: OperationKind::parse(&kind_text).ok_or_else(|| bad_text(1, &kind_text))?,
        created_at_ns: row.get(2)?,
        status: OperationStatus::parse(&status_text).ok_or_else(|| bad_text(3, &status_text))?,
        roots: roots.into_iter().map(|p| p.0).collect(),
        dest: dest.map(|p| p.0),
        undo_of: row.get::<_, Option<i64>>(6)?.map(OperationId),
        undone_by: row.get::<_, Option<i64>>(7)?.map(OperationId),
        action_count: usize::try_from(count).unwrap_or(0),
    })
}

fn action_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActionRecord> {
    let action_text: String = row.get(3)?;
    let status_text: String = row.get(4)?;
    let size: Option<i64> = row.get(5)?;
    let mtime: Option<i64> = row.get(6)?;
    let seq: i64 = row.get(2)?;
    Ok(ActionRecord {
        id: ActionId(row.get(0)?),
        operation: OperationId(row.get(1)?),
        seq: u32::try_from(seq).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(2, seq))?,
        action: from_json_col(3, &action_text)?,
        status: ActionStatus::parse(&status_text).ok_or_else(|| bad_text(4, &status_text))?,
        after: match (size, mtime) {
            (Some(size), Some(mtime_ns)) => Some(FileStamp {
                size: u64::try_from(size)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, size))?,
                mtime_ns,
            }),
            _ => None,
        },
        reason: row.get(7)?,
    })
}

impl Journal {
    /// Open (creating parent dirs and the schema if needed) for writing.
    ///
    /// Outside tests only [`crate::session::Session`] calls this.
    pub fn open(path: &Path) -> Result<Journal, JournalError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                JournalError::Unavailable(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
        let mut journal = Journal::setup(
            Connection::open(path)
                .map_err(JournalError::from)
                .map_err(unavailable_on_open)?,
        )?;
        journal.identity = Some(FileIdentity::of(path).map_err(|e| {
            JournalError::Unavailable(format!("cannot stat {}: {e}", path.display()))
        })?);
        Ok(journal)
    }

    /// In-memory journal for tests and dry runs.
    pub fn open_in_memory() -> Result<Journal, JournalError> {
        Journal::setup(Connection::open_in_memory()?)
    }

    fn setup(mut conn: Connection) -> Result<Journal, JournalError> {
        let configure = |conn: &mut Connection| -> Result<(), JournalError> {
            conn.busy_timeout(std::time::Duration::from_millis(2000))?;
            let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
            conn.pragma_update(None, "synchronous", "FULL")?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            schema::migrate(conn)
        };
        configure(&mut conn).map_err(unavailable_on_open)?;
        Ok(Journal {
            conn,
            schema: schema::SCHEMA_VERSION,
            identity: None,
            #[cfg(feature = "test-util")]
            write_budget: None,
        })
    }

    /// Open an existing journal read-only, without migrations or locks.
    /// `Ok(None)` if there is no journal yet.
    pub fn open_read_only(path: &Path) -> Result<Option<Journal>, JournalError> {
        if !path
            .try_exists()
            .map_err(|e| JournalError::Unavailable(e.to_string()))?
        {
            return Ok(None);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let probe = |conn: Connection| -> Result<(Connection, i64), JournalError> {
            let v = schema::version(&conn)?;
            Ok((conn, v))
        };
        let opened = Connection::open_with_flags(path, flags)
            .map_err(JournalError::from)
            .and_then(probe);
        let (conn, version) = match opened {
            Ok(ok) => ok,
            // A WAL database in a read-only dir can't create its -shm file:
            // fall back to an immutable snapshot read.
            Err(_) => {
                let uri = format!("file:{}?mode=ro&immutable=1", uri_escape(path));
                Connection::open_with_flags(&uri, flags | OpenFlags::SQLITE_OPEN_URI)
                    .map_err(JournalError::from)
                    .and_then(probe)
                    .map_err(unavailable_on_open)?
            }
        };
        if version > schema::SCHEMA_VERSION {
            return Err(JournalError::TooNew(version));
        }
        if version < 1 {
            return Ok(None);
        }
        Ok(Some(Journal {
            conn,
            schema: version,
            identity: None,
            #[cfg(feature = "test-util")]
            write_budget: None,
        }))
    }

    /// Test hook: the (n+1)-th write from now on fails with `Unavailable("injected")`.
    #[cfg(feature = "test-util")]
    pub fn fail_writes_after(&mut self, n: usize) {
        self.write_budget = Some(n);
    }

    #[cfg(feature = "test-util")]
    fn before_write(&mut self) -> Result<(), JournalError> {
        match self.write_budget.as_mut() {
            Some(0) => Err(JournalError::Unavailable("injected".to_owned())),
            Some(n) => {
                *n -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

    #[cfg(not(feature = "test-util"))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn before_write(&mut self) -> Result<(), JournalError> {
        Ok(())
    }

    fn expect_one(changed: usize) -> Result<(), JournalError> {
        if changed == 1 {
            Ok(())
        } else {
            Err(JournalError::Sql(rusqlite::Error::QueryReturnedNoRows))
        }
    }

    /// Record a new operation as `running`.
    pub fn begin_operation(&mut self, plan: &Plan) -> Result<OperationId, JournalError> {
        self.before_write()?;
        if let Some(identity) = &self.identity
            && !identity.still_same()
        {
            return Err(JournalError::Unavailable(format!(
                "the journal {} was removed or replaced while dirust was running",
                identity.path.display()
            )));
        }
        let roots: Vec<EncodedPath<'_>> = plan.roots.iter().map(|p| EncodedPath(p)).collect();
        let roots_json = serde_json::to_string(&roots)?;
        let dest_json = plan
            .dest
            .as_deref()
            .map(|d| serde_json::to_string(&EncodedPath(d)))
            .transpose()?;
        self.conn.execute(
            "INSERT INTO operations (kind, created_at_ns, status, roots_json, dest_json, undo_of) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![plan.kind.as_str(), now_ns(), OperationStatus::Running.as_str(), roots_json, dest_json, plan.undo_of],
        )?;
        Ok(OperationId(self.conn.last_insert_rowid()))
    }

    fn insert_action(
        &mut self,
        op: OperationId,
        seq: u32,
        action: &Action,
        status: ActionStatus,
        reason: Option<&str>,
    ) -> Result<ActionId, JournalError> {
        self.before_write()?;
        let action_json = serde_json::to_string(action).map_err(json_err)?;
        self.conn.execute(
            "INSERT INTO actions (operation_id, seq, action_json, status, reason) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![op.0, seq, action_json, status.as_str(), reason],
        )?;
        Ok(ActionId(self.conn.last_insert_rowid()))
    }

    /// Write-ahead: record an action as `pending` before touching disk.
    pub fn record_pending(
        &mut self,
        op: OperationId,
        seq: u32,
        action: &Action,
    ) -> Result<ActionId, JournalError> {
        self.insert_action(op, seq, action, ActionStatus::Pending, None)
    }

    /// [`Journal::record_pending`] for a folder about to be removed, with the
    /// permission bits it has now.
    pub fn record_pending_removal(
        &mut self,
        op: OperationId,
        seq: u32,
        action: &Action,
        mode: Option<u32>,
    ) -> Result<ActionId, JournalError> {
        self.before_write()?;
        let action_json = serde_json::to_string(action).map_err(json_err)?;
        self.conn.execute(
            "INSERT INTO actions (operation_id, seq, action_json, status, dir_mode) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![op.0, seq, action_json, ActionStatus::Pending.as_str(), mode],
        )?;
        Ok(ActionId(self.conn.last_insert_rowid()))
    }

    /// Folders `op` removed → the permission bits they had, where recorded.
    pub fn removed_dir_modes(
        &self,
        op: OperationId,
    ) -> Result<HashMap<PathBuf, u32>, JournalError> {
        let mut stmt = self.conn.prepare(
            "SELECT action_json, dir_mode FROM actions \
             WHERE operation_id = ?1 AND status = ?2 AND dir_mode IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![op.0, ActionStatus::Done.as_str()], |r| {
            let text: String = r.get(0)?;
            Ok((from_json_col::<Action>(0, &text)?, r.get(1)?))
        })?;
        let mut modes = HashMap::new();
        for row in rows {
            if let (Action::RemoveEmptyDir { path }, mode) = row? {
                modes.insert(path, mode);
            }
        }
        Ok(modes)
    }

    /// Record an action that will not touch disk directly as `skipped`.
    pub fn record_skipped(
        &mut self,
        op: OperationId,
        seq: u32,
        action: &Action,
        reason: &str,
    ) -> Result<ActionId, JournalError> {
        self.insert_action(op, seq, action, ActionStatus::Skipped, Some(reason))
    }

    /// Mark an action applied, with the target's stamp for moves.
    pub fn mark_done(
        &mut self,
        id: ActionId,
        after: Option<FileStamp>,
    ) -> Result<(), JournalError> {
        self.before_write()?;
        let size = after
            .map(|s| i64::try_from(s.size))
            .transpose()
            .map_err(|_| JournalError::Unavailable("file size out of range".to_owned()))?;
        let with_pins = self.schema >= 2;
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE actions SET status = ?1, after_size = ?2, after_mtime_ns = ?3, reason = NULL WHERE id = ?4",
            params![ActionStatus::Done.as_str(), size, after.map(|s| s.mtime_ns), id.0],
        )?;
        Journal::expect_one(changed)?;
        // A hand placement is remembered in the same transaction, so it
        // survives a crash exactly like the action record.
        if let (true, Some(after)) = (with_pins, after) {
            let (text, op): (String, i64) = tx.query_row(
                "SELECT action_json, operation_id FROM actions WHERE id = ?1",
                [id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let action: Action = from_json_col(0, &text)?;
            let target = match &action {
                Action::Move {
                    to, pinned: true, ..
                } => Some(to),
                Action::Pin { path, .. } => Some(path),
                _ => None,
            };
            if let Some(target) = target {
                let path_json = serde_json::to_string(&EncodedPath(target)).map_err(json_err)?;
                tx.execute(
                    "INSERT OR REPLACE INTO pins (path, size, mtime_ns, operation_id) VALUES (?1, ?2, ?3, ?4)",
                    params![path_json, size, after.mtime_ns, op],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Every hand placement; for a path placed more than once, the newest.
    /// Empty for a journal older than schema 2 (opened read-only before its
    /// first write migrates it).
    ///
    /// Placements a crash left `pending` are included with their planned
    /// stamp, so a preview made before the next reconcile respects them.
    pub fn pins(&self) -> Result<Pins, JournalError> {
        let mut pins = Pins::default();
        if self.schema < 2 {
            return Ok(pins);
        }
        for row in self.pin_rows()? {
            pins.insert(row.path, row.stamp);
        }
        for record in self.pending_actions()? {
            match record.action {
                Action::Move {
                    to,
                    stamp,
                    pinned: true,
                    ..
                } => pins.insert(to, stamp),
                Action::Pin { path, stamp } => pins.insert(path, stamp),
                _ => {}
            }
        }
        Ok(pins)
    }

    /// The pins table, oldest operation first.
    fn pin_rows(&self) -> Result<Vec<PinRow>, JournalError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, mtime_ns, operation_id FROM pins ORDER BY operation_id")?;
        let rows = stmt.query_map([], |r| {
            let key: String = r.get(0)?;
            let path: DecodedPath = from_json_col(0, &key)?;
            let size: i64 = r.get(1)?;
            let size = u64::try_from(size)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, size))?;
            Ok(PinRow {
                key,
                path: path.0,
                stamp: FileStamp {
                    size,
                    mtime_ns: r.get(2)?,
                },
                operation: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Files moved away by operations newer than `after` that still stand:
    /// source path → the newest such operation.
    fn moved_away(&self, after: Option<i64>) -> Result<HashMap<PathBuf, i64>, JournalError> {
        let mut stmt = self.conn.prepare(
            "SELECT a.action_json, o.id FROM operations o JOIN actions a ON a.operation_id = o.id \
             WHERE o.id > ?1 AND o.undone_by IS NULL AND o.kind != ?2 AND a.status = ?3 \
             ORDER BY o.id",
        )?;
        let rows = stmt.query_map(
            params![
                after,
                OperationKind::Undo.as_str(),
                ActionStatus::Done.as_str()
            ],
            |r| {
                let text: String = r.get(0)?;
                Ok((from_json_col::<Action>(0, &text)?, r.get(1)?))
            },
        )?;
        let mut moved = HashMap::new();
        for row in rows {
            if let (Action::Move { from, .. }, op) = row? {
                moved.insert(from, op);
            }
        }
        Ok(moved)
    }

    /// Delete pins under `under` whose file definitely changed: a regular
    /// file with another stamp, or a missing file whose folder still exists.
    /// Kept: pins in a missing folder (an unmounted drive), on an error, and
    /// of files that a later operation moved away, since undoing that
    /// operation brings them back. Returns how many were deleted.
    pub fn prune_stale_pins(
        &mut self,
        fs: &dyn FileSystem,
        under: &[PathBuf],
    ) -> Result<usize, JournalError> {
        if self.schema < 2 {
            return Ok(0);
        }
        let mut stale: Vec<PinRow> = self.pin_rows()?;
        stale.retain(|pin| {
            under.iter().any(|u| is_within(&pin.path, u))
                && match fs.entry(&pin.path) {
                    Ok((EntryKind::File, now)) => now != pin.stamp,
                    Ok(_) => false,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => pin
                        .path
                        .parent()
                        .is_some_and(|p| matches!(fs.entry(p), Ok((EntryKind::Dir, _)))),
                    Err(_) => false,
                }
        });
        if stale.is_empty() {
            return Ok(0);
        }
        let moved_away = self.moved_away(stale.iter().map(|pin| pin.operation).min())?;
        stale.retain(|pin| {
            moved_away
                .get(&pin.path)
                .is_none_or(|op| *op <= pin.operation)
        });
        if stale.is_empty() {
            return Ok(0);
        }
        self.before_write()?;
        let tx = self.conn.transaction()?;
        for pin in &stale {
            tx.execute(
                "DELETE FROM pins WHERE path = ?1 AND operation_id = ?2",
                params![pin.key, pin.operation],
            )?;
        }
        tx.commit()?;
        Ok(stale.len())
    }

    fn set_action_status(
        &mut self,
        id: ActionId,
        status: ActionStatus,
        reason: &str,
    ) -> Result<(), JournalError> {
        self.before_write()?;
        let changed = self.conn.execute(
            "UPDATE actions SET status = ?1, reason = ?2 WHERE id = ?3",
            params![status.as_str(), reason, id.0],
        )?;
        Journal::expect_one(changed)
    }

    /// Mark an action failed.
    pub fn mark_failed(&mut self, id: ActionId, reason: &str) -> Result<(), JournalError> {
        self.set_action_status(id, ActionStatus::Failed, reason)
    }

    /// Mark an action skipped.
    pub fn mark_skipped(&mut self, id: ActionId, reason: &str) -> Result<(), JournalError> {
        self.set_action_status(id, ActionStatus::Skipped, reason)
    }

    /// Set the final status of an operation.
    pub fn finish_operation(
        &mut self,
        op: OperationId,
        status: OperationStatus,
    ) -> Result<(), JournalError> {
        self.before_write()?;
        let changed = self.conn.execute(
            "UPDATE operations SET status = ?1 WHERE id = ?2",
            params![status.as_str(), op.0],
        )?;
        Journal::expect_one(changed)
    }

    /// Record that `by` fully reversed `op`.
    pub fn set_undone_by(&mut self, op: OperationId, by: OperationId) -> Result<(), JournalError> {
        self.before_write()?;
        let with_pins = self.schema >= 2;
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE operations SET undone_by = ?1 WHERE id = ?2",
            params![by.0, op.0],
        )?;
        Journal::expect_one(changed)?;
        // Undone placements are no longer hand placements.
        if with_pins {
            tx.execute("DELETE FROM pins WHERE operation_id = ?1", [op.0])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Newest first.
    pub fn list_operations(&self, limit: usize) -> Result<Vec<OperationRecord>, JournalError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {OPERATION_COLUMNS} FROM operations o ORDER BY o.id DESC LIMIT ?1"
        ))?;
        let rows = stmt.query_map([limit], operation_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// One operation by id.
    pub fn operation(&self, op: OperationId) -> Result<Option<OperationRecord>, JournalError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {OPERATION_COLUMNS} FROM operations o WHERE o.id = ?1"),
                [op.0],
                operation_from_row,
            )
            .optional()?)
    }

    /// Actions of an operation, by `seq`.
    pub fn actions(&self, op: OperationId) -> Result<Vec<ActionRecord>, JournalError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ACTION_COLUMNS} FROM actions WHERE operation_id = ?1 ORDER BY seq"
        ))?;
        let rows = stmt.query_map([op.0], action_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every `pending` action (left by a crash), oldest first.
    pub fn pending_actions(&self) -> Result<Vec<ActionRecord>, JournalError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {ACTION_COLUMNS} FROM actions WHERE status = ?1 ORDER BY operation_id, seq"
        ))?;
        let rows = stmt.query_map([ActionStatus::Pending.as_str()], action_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Operations still marked `running` with no pending actions left.
    pub fn running_without_pending(&self) -> Result<Vec<OperationId>, JournalError> {
        let mut stmt = self.conn.prepare(
            "SELECT o.id FROM operations o WHERE o.status = ?1 AND NOT EXISTS \
             (SELECT 1 FROM actions a WHERE a.operation_id = o.id AND a.status = ?2) ORDER BY o.id",
        )?;
        let rows = stmt.query_map(
            params![
                OperationStatus::Running.as_str(),
                ActionStatus::Pending.as_str()
            ],
            |r| r.get(0).map(OperationId),
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Operations not marked `undone_by` that have finished undo operations,
    /// each with its newest such undo: candidates for `undone_by` repair.
    pub fn unmarked_undo_targets(&self) -> Result<Vec<(OperationId, OperationId)>, JournalError> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, MAX(u.id) FROM operations t JOIN operations u \
             ON u.undo_of = t.id AND u.kind = ?1 AND u.status != ?2 \
             WHERE t.undone_by IS NULL GROUP BY t.id ORDER BY t.id",
        )?;
        let rows = stmt.query_map(
            params![
                OperationKind::Undo.as_str(),
                OperationStatus::Running.as_str()
            ],
            |r| Ok((OperationId(r.get(0)?), OperationId(r.get(1)?))),
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Fix a `pending` action found after a crash.
    pub fn resolve_pending(
        &mut self,
        id: ActionId,
        status: ActionStatus,
        after: Option<FileStamp>,
        reason: &str,
    ) -> Result<(), JournalError> {
        match status {
            ActionStatus::Done => self.mark_done(id, after),
            other => self.set_action_status(id, other, reason),
        }
    }

    /// Newest non-undo operation, not fully undone, with at least one `done` action.
    pub fn latest_undoable(&self) -> Result<Option<OperationId>, JournalError> {
        Ok(self
            .conn
            .query_row(
                "SELECT o.id FROM operations o WHERE o.kind != ?1 AND o.undone_by IS NULL AND EXISTS \
                 (SELECT 1 FROM actions a WHERE a.operation_id = o.id AND a.status = ?2) ORDER BY o.id DESC LIMIT 1",
                params![OperationKind::Undo.as_str(), ActionStatus::Done.as_str()],
                |r| r.get(0).map(OperationId),
            )
            .optional()?)
    }

    /// Rows of `target` already reversed by `done` actions of earlier undo
    /// operations (`undo_of = target`). Matched by paths (stamps ignored),
    /// one original per reversal: each reversal consumes the newest unmatched
    /// original with the same path key, since undo runs newest first.
    pub fn reversed_actions(&self, target: OperationId) -> Result<Vec<ActionId>, JournalError> {
        let undo_ops: Vec<i64> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM operations WHERE undo_of = ?1 AND kind = ?2")?;
            let rows = stmt.query_map(params![target.0, OperationKind::Undo.as_str()], |r| {
                r.get(0)
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let mut undone = Vec::new();
        for id in undo_ops {
            undone.extend(
                self.actions(OperationId(id))?
                    .into_iter()
                    .filter(|a| a.status == ActionStatus::Done)
                    .map(|a| a.action),
            );
        }
        if undone.is_empty() {
            return Ok(Vec::new());
        }
        let mut originals: Vec<ActionRecord> = self
            .actions(target)?
            .into_iter()
            .filter(|orig| orig.status == ActionStatus::Done)
            .collect();
        originals.sort_by_key(|orig| std::cmp::Reverse(orig.seq));
        let mut consumed = vec![false; originals.len()];
        let mut reversed = Vec::new();
        for u in &undone {
            let hit = originals
                .iter()
                .zip(consumed.iter_mut())
                .find(|(orig, used)| !**used && key(&orig.action) == inverse_key(u));
            if let Some((orig, used)) = hit {
                *used = true;
                reversed.push(orig.id);
            }
        }
        Ok(reversed)
    }
}

fn uri_escape(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            '\\' => out.push('/'),
            c => out.push(c),
        }
    }
    out
}
