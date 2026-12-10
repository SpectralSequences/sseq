//! Blob rows: their tables, keys, encoding and SQL.

use std::sync::Arc;

use super::exec::{Stmt, Value};

/// Blobs at least this long are zstd-compressed if that makes them smaller. Raising it saves
/// compression time on small rows at the cost of space.
const COMPRESS_MIN: usize = 4096;

/// The zstd level for compressed blobs. Higher levels trade write time for space; the gain past
/// the default is small on vector data.
const ZSTD_LEVEL: i32 = 3;

/// Which kind of quasi-inverse a `quasi_inverses` row holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum QiKind {
    /// The quasi-inverse of a standard resolution's differential.
    Res,
    /// The quasi-inverse of a standard resolution's augmentation.
    Augmentation,
    /// A Nassau command stream.
    Nassau,
}

impl QiKind {
    /// The value of the `kind` column.
    pub fn name(self) -> &'static str {
        match self {
            Self::Res => "res",
            Self::Augmentation => "augmentation",
            Self::Nassau => "nassau",
        }
    }
}

/// A table of blob rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tab {
    /// The `bidegrees` row, whose `Cell::dim` is `num_gens`. It is not a blob table; only the
    /// write overlay uses this, and its SQL is written out where it is used.
    Bidegree,
    Generator,
    Augmentation,
    Kernel,
    Qi(QiKind),
    MapValue,
    SecComposite,
    SecIntermediate,
    SecHomotopy,
}

/// The column layout of a [`Tab`].
struct Layout {
    table: &'static str,
    /// Names of the owner columns: one or two.
    owner: &'static [&'static str],
    indexed: bool,
    has_dim: bool,
}

impl Tab {
    /// The table and columns that hold this kind of row.
    fn layout(self) -> Layout {
        let (table, owner, indexed, has_dim): (_, &'static [&'static str], _, _) = match self {
            Self::Bidegree => ("bidegrees", &["complex"], false, false),
            Self::Generator => ("generators", &["complex"], true, true),
            Self::Augmentation => ("augmentations", &["complex"], true, true),
            Self::Kernel => ("kernels", &["complex"], false, false),
            Self::Qi(_) => ("quasi_inverses", &["complex", "kind"], false, false),
            Self::MapValue => ("map_values", &["map"], true, true),
            Self::SecComposite => ("secondary_composite", &["complex", "map"], true, false),
            Self::SecIntermediate => ("secondary_intermediate", &["complex", "map"], true, true),
            Self::SecHomotopy => ("secondary_homotopy", &["complex", "map"], true, true),
        };
        Layout {
            table,
            owner,
            indexed,
            has_dim,
        }
    }

    /// Whether rows are per generator rather than per bidegree.
    pub fn indexed(self) -> bool {
        self.layout().indexed
    }
}

/// The address of one blob row.
///
/// `owner` is the complex or map id; `sub` is the map id for the secondary tables and unused
/// elsewhere. `idx` is `-1` for per-bidegree tables. The field order makes the rows of one
/// bidegree a contiguous range of keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub tab: Tab,
    pub owner: i64,
    pub sub: i64,
    pub n: i32,
    pub s: i32,
    pub idx: i32,
}

/// A decoded blob row.
#[derive(Debug, Clone)]
pub struct Cell {
    /// The vector length, for tables that hold vectors; 0 otherwise.
    pub dim: usize,
    pub data: Arc<[u8]>,
}

/// SQL text per table and operation, built once.
struct SqlSet {
    put: String,
    delete: String,
    get_one: String,
    get_bidegree: String,
}

/// The SQL for `tab`, built on first use.
fn sql_set(tab: Tab) -> &'static SqlSet {
    use std::sync::LazyLock;
    const TABS: [Tab; 10] = [
        Tab::Generator,
        Tab::Augmentation,
        Tab::Kernel,
        Tab::Qi(QiKind::Res),
        Tab::Qi(QiKind::Augmentation),
        Tab::Qi(QiKind::Nassau),
        Tab::MapValue,
        Tab::SecComposite,
        Tab::SecIntermediate,
        Tab::SecHomotopy,
    ];
    static SETS: LazyLock<Vec<(Tab, SqlSet)>> =
        LazyLock::new(|| TABS.iter().map(|&t| (t, build_sql(t))).collect());
    &SETS.iter().find(|(t, _)| *t == tab).unwrap().1
}

/// Build the SQL for `tab` from its [`Layout`].
fn build_sql(tab: Tab) -> SqlSet {
    let l = tab.layout();
    let mut key_cols: Vec<&str> = l.owner.to_vec();
    key_cols.extend(["n", "s"]);
    if l.indexed {
        key_cols.push("idx");
    }
    let mut cols = key_cols.clone();
    if l.has_dim {
        cols.push("dim");
    }
    cols.extend(["codec", "data", "crc"]);
    let placeholders = vec!["?"; cols.len()].join(", ");
    let updates = cols[key_cols.len()..]
        .iter()
        .map(|c| format!("{c} = excluded.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let key_where = key_cols
        .iter()
        .map(|c| format!("{c} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let bidegree_where = key_cols[..key_cols.len() - usize::from(l.indexed)]
        .iter()
        .map(|c| format!("{c} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let dim = if l.has_dim { "dim" } else { "0" };
    let idx = if l.indexed { "idx" } else { "-1" };
    let table = l.table;
    SqlSet {
        put: format!(
            "INSERT INTO {table} ({}) VALUES ({placeholders}) ON CONFLICT DO UPDATE SET {updates}",
            cols.join(", ")
        ),
        delete: format!("DELETE FROM {table} WHERE {key_where}"),
        get_one: format!("SELECT {idx}, {dim}, codec, data, crc FROM {table} WHERE {key_where}"),
        get_bidegree: format!(
            "SELECT {idx}, {dim}, codec, data, crc FROM {table} WHERE {bidegree_where} ORDER BY \
             {idx}"
        ),
    }
}

impl Key {
    /// The parameters that select this key's bidegree.
    fn owner_params(&self) -> Vec<Value> {
        let l = self.tab.layout();
        let mut v = vec![Value::Int(self.owner)];
        if l.owner.len() == 2 {
            v.push(match self.tab {
                Tab::Qi(kind) => kind.name().into(),
                _ => Value::Int(self.sub),
            });
        }
        v.push(self.n.into());
        v.push(self.s.into());
        v
    }

    /// The parameters that select this key's row.
    fn params(&self) -> Vec<Value> {
        let mut v = self.owner_params();
        if self.tab.indexed() {
            v.push(self.idx.into());
        }
        v
    }

    /// The statement that writes `cell` at this key.
    pub fn put(&self, cell: &Cell) -> Stmt {
        let mut params = self.params();
        if self.tab.layout().has_dim {
            params.push(Value::Int(cell.dim as i64));
        }
        let (codec, stored) = encode(&cell.data);
        params.push(Value::Int(codec));
        params.push(Value::Blob(stored));
        params.push(Value::Int(crc(&cell.data)));
        Stmt::new(sql_set(self.tab).put.clone(), params)
    }

    /// The statement that deletes the row at this key.
    pub fn delete(&self) -> Stmt {
        Stmt::new(sql_set(self.tab).delete.clone(), self.params())
    }

    /// The statement that reads the row at this key.
    pub fn get_one(&self) -> Stmt {
        Stmt::new(sql_set(self.tab).get_one.clone(), self.params())
    }

    /// The statement that reads every row of this key's bidegree, in `idx` order.
    pub fn get_bidegree(&self) -> Stmt {
        Stmt::new(sql_set(self.tab).get_bidegree.clone(), self.owner_params())
    }
}

/// The crc32c the `crc` column holds, as SQLite stores it.
pub fn crc(data: &[u8]) -> i64 {
    i64::from(crc32c::crc32c(data))
}

/// Compress `data` when that pays; returns the codec and the stored bytes.
fn encode(data: &Arc<[u8]>) -> (i64, Arc<[u8]>) {
    if data.len() >= COMPRESS_MIN
        && let Some(z) = compress(data)
        && z.len() < data.len()
    {
        return (1, z.into());
    }
    (0, Arc::clone(data))
}

/// `data` compressed with zstd, or `None` if compression fails.
#[cfg(any(unix, windows))]
fn compress(data: &[u8]) -> Option<Vec<u8>> {
    zstd::bulk::compress(data, ZSTD_LEVEL).ok()
}

/// Decompress a zstd blob.
#[cfg(any(unix, windows))]
fn decompress(stored: &[u8]) -> anyhow::Result<Vec<u8>> {
    // The frame records its content size, so this allocates exactly once.
    let len = zstd::zstd_safe::get_frame_content_size(stored)
        .ok()
        .flatten()
        .ok_or_else(|| anyhow::anyhow!("zstd frame without a content size"))?;
    Ok(zstd::bulk::decompress(stored, len as usize)?)
}

/// Never compress: zstd is unavailable here, and targets without an OS never open a save.
#[cfg(not(any(unix, windows)))]
fn compress(_: &[u8]) -> Option<Vec<u8>> {
    None
}

/// Fail: zstd is unavailable here, and targets without an OS never open a save.
#[cfg(not(any(unix, windows)))]
fn decompress(_: &[u8]) -> anyhow::Result<Vec<u8>> {
    anyhow::bail!("zstd is not available on this target")
}

/// Decode one `(idx, dim, codec, data, crc)` result row, checking its crc.
pub fn decode_row(row: &[Value]) -> anyhow::Result<(i32, Cell)> {
    let idx = row[0].int()? as i32;
    let dim = row[1].int()? as usize;
    let codec = row[2].int()?;
    let stored = row[3].blob()?;
    let expected = row[4].int()?;
    let data: Arc<[u8]> = match codec {
        0 => Arc::clone(stored),
        1 => decompress(stored)?.into(),
        c => anyhow::bail!("unknown codec {c}"),
    };
    let got = crc(&data);
    anyhow::ensure!(
        got == expected,
        "checksum mismatch in a save row (idx {idx}): stored {expected:#x}, computed {got:#x}"
    );
    Ok((idx, Cell { dim, data }))
}
