//! Runs save SQL directly on a database file.

use std::{path::Path, sync::Mutex, time::Duration};

use anyhow::Context;
use rusqlite::{
    Connection, OpenFlags, TransactionBehavior,
    types::{ToSqlOutput, ValueRef},
};

use super::exec::{Rows, SqlExec, Stmt, Value};

impl rusqlite::ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Self::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Self::Int(x) => ToSqlOutput::Borrowed(ValueRef::Integer(*x)),
            Self::Text(x) => ToSqlOutput::Borrowed(ValueRef::Text(x.as_bytes())),
            Self::Blob(x) => ToSqlOutput::Borrowed(ValueRef::Blob(x)),
        })
    }
}

impl TryFrom<ValueRef<'_>> for Value {
    type Error = anyhow::Error;

    fn try_from(v: ValueRef<'_>) -> anyhow::Result<Self> {
        Ok(match v {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(x) => Self::Int(x),
            ValueRef::Text(x) => Self::Text(std::str::from_utf8(x)?.into()),
            ValueRef::Blob(x) => Self::Blob(x.into()),
            ValueRef::Real(x) => anyhow::bail!("unexpected REAL value {x} in a save"),
        })
    }
}

/// Runs SQL directly on a database file that this process holds exclusively.
pub struct LocalExec {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for LocalExec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalExec").finish_non_exhaustive()
    }
}

impl LocalExec {
    /// Open (creating if needed) the database at `path` and take its exclusive lock.
    ///
    /// Fails at once, rather than waiting, if another process holds the file: concurrent jobs must
    /// go through `save_server`.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("Failed to open save database {path:?}"))?;
        conn.busy_timeout(Duration::ZERO)?;
        // `page_size` only takes effect before the first table exists. Large pages suit the
        // megabyte-sized vector rows; the journal must be a rollback journal, because WAL needs
        // shared memory that does not work on a network filesystem. In exclusive locking mode the
        // first write transaction takes the lock and keeps it.
        conn.execute_batch(
            "PRAGMA page_size = 65536;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA journal_mode = PERSIST;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             BEGIN EXCLUSIVE; COMMIT;",
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy => {
                anyhow::anyhow!(
                    "Save database {path:?} is in use by another process. Jobs that share a save \
                     must go through a save server: run the `save_server` example on it, and \
                     every job finds it through {:?}.",
                    super::remote::addr_path(path)
                )
            }
            e => anyhow::Error::new(e).context(format!("Failed to lock {path:?}")),
        })?;
        super::schema::init(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

impl SqlExec for LocalExec {
    fn batch(&self, stmts: &[Stmt]) -> anyhow::Result<Vec<Rows>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            let mut prepared = tx
                .prepare_cached(&stmt.sql)
                .with_context(|| format!("Failed to prepare {:?}", stmt.sql))?;
            let ncols = prepared.column_count();
            let mut rows = prepared
                .query(rusqlite::params_from_iter(&stmt.params))
                .with_context(|| format!("Failed to run {:?}", stmt.sql))?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(
                    (0..ncols)
                        .map(|i| Value::try_from(row.get_ref(i)?))
                        .collect::<anyhow::Result<Vec<_>>>()?,
                );
            }
            out.push(result);
        }
        tx.commit()?;
        Ok(out)
    }
}
