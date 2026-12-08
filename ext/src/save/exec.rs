//! The SQL boundary every save operation goes through.

use std::{borrow::Cow, sync::Arc};

/// A SQL value as it crosses the [`SqlExec`] boundary.
///
/// Blobs are `Arc<[u8]>` so that queueing a write and resending it after a failed request never
/// copies the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Int(i64),
    Text(Arc<str>),
    Blob(Arc<[u8]>),
}

impl Value {
    /// The integer, or an error naming what was found instead.
    pub fn int(&self) -> anyhow::Result<i64> {
        match self {
            Self::Int(x) => Ok(*x),
            v => anyhow::bail!("expected an integer column, found {v:?}"),
        }
    }

    /// The integer, or `None` for SQL `NULL`.
    pub fn opt_int(&self) -> anyhow::Result<Option<i64>> {
        match self {
            Self::Null => Ok(None),
            v => v.int().map(Some),
        }
    }

    /// The text, or an error naming what was found instead.
    pub fn text(&self) -> anyhow::Result<&str> {
        match self {
            Self::Text(x) => Ok(x),
            v => anyhow::bail!("expected a text column, found {v:?}"),
        }
    }

    /// The text, or `None` for SQL `NULL`.
    pub fn opt_text(&self) -> anyhow::Result<Option<&str>> {
        match self {
            Self::Null => Ok(None),
            v => v.text().map(Some),
        }
    }

    /// The blob, or an error naming what was found instead.
    pub fn blob(&self) -> anyhow::Result<&Arc<[u8]>> {
        match self {
            Self::Blob(x) => Ok(x),
            v => anyhow::bail!("expected a blob column, found {v:?}"),
        }
    }

    /// The payload size this value adds to a request, for write-queue accounting.
    pub fn size(&self) -> usize {
        match self {
            Self::Null | Self::Int(_) => 8,
            Self::Text(x) => x.len(),
            Self::Blob(x) => x.len(),
        }
    }
}

impl From<i64> for Value {
    fn from(x: i64) -> Self {
        Self::Int(x)
    }
}

impl From<i32> for Value {
    fn from(x: i32) -> Self {
        Self::Int(x.into())
    }
}

impl From<&str> for Value {
    fn from(x: &str) -> Self {
        Self::Text(x.into())
    }
}

impl From<Option<i64>> for Value {
    fn from(x: Option<i64>) -> Self {
        x.map_or(Self::Null, Self::Int)
    }
}

/// One SQL statement and its positional parameters.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub sql: Cow<'static, str>,
    pub params: Vec<Value>,
}

impl Stmt {
    /// A statement with the given positional parameters.
    pub fn new(sql: impl Into<Cow<'static, str>>, params: Vec<Value>) -> Self {
        Self {
            sql: sql.into(),
            params,
        }
    }

    /// The payload size of the parameters, for write-queue accounting.
    pub fn size(&self) -> usize {
        self.params.iter().map(Value::size).sum()
    }
}

/// The rows one statement returned.
pub type Rows = Vec<Vec<Value>>;

/// Where save SQL runs: the database file itself, or a server that owns it.
pub trait SqlExec: Send + Sync + std::fmt::Debug {
    /// Run `stmts` as one transaction and return the rows of each.
    ///
    /// Either every statement takes effect or none does, and no transaction outlives the call, so
    /// a client that dies between calls never holds a lock.
    fn batch(&self, stmts: &[Stmt]) -> anyhow::Result<Vec<Rows>>;
}
