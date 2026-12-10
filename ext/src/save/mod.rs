//! The save system: one SQLite database of complexes, the maps between them and secondary lifts.

// Without an OS there is no database to open, so the machinery behind `SaveDb::open` is unused.
#![cfg_attr(not(any(unix, windows)), allow(dead_code))]

mod exec;
#[cfg(any(unix, windows))]
mod local;
mod nassau_qi;
mod queue;
#[cfg(any(unix, windows))]
pub mod remote;
mod rows;
#[cfg(any(unix, windows))]
mod schema;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
};

use anyhow::Context;
use fp::{prime::ValidPrime, vector::FpVector};
use sseq::coordinates::{Bidegree, BidegreeGenerator};

pub use self::{
    exec::{Rows, SqlExec, Stmt, Value},
    nassau_qi::{NassauCommand, NassauQiReader, NassauQiWriter},
    rows::QiKind,
};
use self::{
    queue::{Pending, WriteQueue},
    rows::{Cell, Key, Tab},
};

/// The algorithm that produced a resolution. Two resolutions of one module by different
/// algorithms are different complexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComplexKind {
    Standard,
    /// The standard algorithm over an unstable algebra, whose free modules have a different basis.
    StandardUnstable,
    Nassau,
}

impl ComplexKind {
    /// The name stored in the `kind` column of `complexes`.
    fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::StandardUnstable => "standard_unstable",
            Self::Nassau => "nassau",
        }
    }
}

/// How a named map was built, checked when the map is reopened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// Lifted from a class: the coefficients of the generators of its bidegree.
    Class(Vec<u32>),
    /// Lifted from a module homomorphism.
    ModuleHom,
}

/// One open save database, shared by every handle in this process.
struct SaveDb {
    path: PathBuf,
    exec: Arc<dyn SqlExec>,
    queue: WriteQueue,
    run: i64,
}

impl std::fmt::Debug for SaveDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveDb")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The databases this process has open, so that every handle on one file shares its connection
/// and write queue.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<SaveDb>>>> = LazyLock::new(Default::default);

/// Subdirectories of a save in the format before the zarr store, one per kind of data.
///
/// A new database beside them would silently recompute everything, so [`db_path`] refuses them.
const OLD_FORMAT_DIRS: [&str; 11] = [
    "kernels",
    "differentials",
    "res_qis",
    "augmentation_qis",
    "secondary_composites",
    "secondary_intermediates",
    "secondary_homotopys",
    "chain_maps",
    "chain_homotopys",
    "nassau_differentials",
    "nassau_qis",
];

/// The database file a save path names.
///
/// A directory holds `save.db`; a path ending in `.db` is the file itself; any other path that
/// does not exist yet is created as a directory holding `save.db`, since callers usually name a
/// save directory.
fn db_path(path: &Path) -> anyhow::Result<PathBuf> {
    let file = if path.is_dir() {
        anyhow::ensure!(
            !path.join("zarr.json").exists(),
            "{path:?} is a save in the legacy zarr layout, which this build cannot read. Convert \
             it with the `migrate_save` example on the `sqlite-save-migrate` branch"
        );
        if let Some(old) = OLD_FORMAT_DIRS.iter().find(|dir| path.join(dir).is_dir()) {
            anyhow::bail!(
                "{path:?} holds a save in the format before the zarr store (it has {old}/), which \
                 this version cannot read; use a separate save directory"
            );
        }
        path.join("save.db")
    } else if path.exists() || path.extension().is_some_and(|e| e == "db") {
        path.to_owned()
    } else {
        std::fs::create_dir_all(path)
            .with_context(|| format!("Failed to create save directory {path:?}"))?;
        path.join("save.db")
    };
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty());
    let dir = match dir {
        Some(d) => {
            std::fs::create_dir_all(d)?;
            std::fs::canonicalize(d)?
        }
        None => std::env::current_dir()?,
    };
    Ok(dir.join(file.file_name().unwrap()))
}

impl SaveDb {
    /// The database at the save path `path`, shared with any handle in this process that already
    /// has it open, through a save server if one holds the file.
    #[cfg(any(unix, windows))]
    fn open(path: &Path) -> anyhow::Result<Arc<Self>> {
        let path = db_path(path)?;
        let mut open = OPEN.lock().unwrap();
        if let Some(db) = open.get(&path).and_then(Weak::upgrade) {
            return Ok(db);
        }
        let exec: Arc<dyn SqlExec> = match remote::RemoteExec::discover(&path)? {
            Some(remote) => Arc::new(remote),
            None => Arc::new(local::LocalExec::open(&path)?),
        };
        let run = register_run(&*exec)?;
        let db = Arc::new(Self {
            queue: WriteQueue::new(Arc::clone(&exec)),
            path: path.clone(),
            exec,
            run,
        });
        open.insert(path, Arc::downgrade(&db));
        Ok(db)
    }

    /// Fail: this target has no file system to save to.
    #[cfg(not(any(unix, windows)))]
    fn open(path: &Path) -> anyhow::Result<Arc<Self>> {
        anyhow::bail!("Saving is not supported on this target (asked to open {path:?})")
    }

    /// Run one statement now, outside the write queue.
    fn query(&self, stmt: Stmt) -> anyhow::Result<Rows> {
        Ok(self.exec.batch(&[stmt])?.pop().unwrap_or_default())
    }
}

/// Record this process in `runs` and return its id.
fn register_run(exec: &dyn SqlExec) -> anyhow::Result<i64> {
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok();
    let argv = serde_json::to_string(&std::env::args().collect::<Vec<_>>())?;
    let rows = exec.batch(&[Stmt::new(
        "INSERT INTO runs (started, host, pid, argv) VALUES (?, ?, ?, ?) RETURNING id",
        vec![
            Value::Int(started),
            host.as_deref().map_or(Value::Null, Value::from),
            Value::Int(std::process::id().into()),
            argv.as_str().into(),
        ],
    )])?;
    rows[0][0][0].int()
}

/// What a resolution has told its store about itself before the complex row is looked up.
#[derive(Debug, Default)]
struct Binding {
    kind: Option<ComplexKind>,
    algebra: Option<(u32, u32, String)>,
    name: Option<String>,
    /// The spec the complex was resolved with, once it has been.
    spec: Option<String>,
}

/// The id of a complex in the database and its prime.
#[derive(Debug, Clone, Copy)]
struct Resolved {
    id: i64,
    p: ValidPrime,
}

/// A complex whose row is created on first use, once the resolution has bound its algebra and
/// (optionally) its module spec.
#[derive(Debug, Default)]
struct ComplexSlot {
    binding: Mutex<Binding>,
    resolved: OnceLock<Resolved>,
}

/// What a [`SaveStore`] reads and writes: a complex, or a map out of one.
#[derive(Debug, Clone)]
enum Scope {
    Complex(Arc<ComplexSlot>),
    Map {
        complex: i64,
        map: i64,
        p: ValidPrime,
    },
}

/// A handle on the part of a save that belongs to one complex, or to one map out of it.
#[derive(Clone)]
pub struct SaveStore {
    db: Arc<SaveDb>,
    scope: Scope,
}

impl std::fmt::Debug for SaveStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveStore")
            .field("path", &self.db.path)
            .field("scope", &self.scope)
            .finish()
    }
}

/// The differentials (and augmentations, for standard resolutions) of the generators of one
/// bidegree.
#[derive(Debug, Default)]
pub struct Step {
    pub differentials: Vec<FpVector>,
    pub augmentations: Vec<FpVector>,
}

/// Everything a resolution step writes, committed together.
#[derive(Debug, Default)]
pub struct StepWrite {
    pub differentials: Vec<FpVector>,
    /// `None` for resolutions whose augmentation the differential determines.
    pub augmentations: Option<Vec<FpVector>>,
    pub quasi_inverses: Vec<(QiKind, Vec<u8>)>,
    /// A kernel this step makes obsolete.
    pub delete_kernel: Option<Bidegree>,
}

/// The cell storing `v`.
fn vector_cell(v: &FpVector) -> Cell {
    let mut data = Vec::new();
    v.to_bytes(&mut data).expect("writing to a Vec cannot fail");
    Cell {
        dim: v.len(),
        data: data.into(),
    }
}

/// The cell storing the opaque bytes `data`.
fn blob_cell(data: Vec<u8>) -> Cell {
    Cell {
        dim: 0,
        data: data.into(),
    }
}

impl SaveStore {
    /// Open the save at `path` (see [`db_path`]) for a complex that is not yet identified.
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        Ok(Self {
            db: SaveDb::open(path.as_ref())?,
            scope: Scope::Complex(Default::default()),
        })
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.db.path
    }

    /// Block until every write so far is committed.
    pub fn flush(&self) -> anyhow::Result<()> {
        self.db.queue.flush()
    }

    /// Commit everything, then run SQLite's foreign key and structural checks on the whole
    /// database. Reads the whole file, so it takes a while on a large save.
    pub fn verify(&self) -> anyhow::Result<()> {
        self.flush()?;
        let violations = self
            .db
            .query(Stmt::new("PRAGMA foreign_key_check", vec![]))?;
        anyhow::ensure!(
            violations.is_empty(),
            "{} foreign key violations, e.g. {:?}",
            violations.len(),
            violations[0]
        );
        let check = self.db.query(Stmt::new("PRAGMA quick_check", vec![]))?;
        anyhow::ensure!(
            check.len() == 1 && check[0][0] == Value::from("ok"),
            "quick_check failed: {check:?}"
        );
        Ok(())
    }

    /// The complex this store is scoped to, or an error for a map's store.
    fn slot(&self) -> anyhow::Result<&ComplexSlot> {
        match &self.scope {
            Scope::Complex(slot) => Ok(slot),
            Scope::Map { .. } => anyhow::bail!("This operation needs a complex, not a map"),
        }
    }

    /// Record which algorithm and algebra this complex is resolved with.
    ///
    /// Checked against the stored complex when it is looked up: reopening a complex over a
    /// different algebra is an error.
    pub fn bind_to_algebra(
        &self,
        kind: ComplexKind,
        algebra_magic: u32,
        prime: u32,
        algebra_prefix: &str,
    ) -> anyhow::Result<()> {
        let mut binding = self.slot()?.binding.lock().unwrap();
        binding.kind = Some(kind);
        binding.algebra = Some((algebra_magic, prime, algebra_prefix.to_owned()));
        Ok(())
    }

    /// Record a human-readable label for the complex. Informational only.
    pub fn set_complex_name(&self, name: &str) -> anyhow::Result<()> {
        let slot = self.slot()?;
        slot.binding.lock().unwrap().name = Some(name.to_owned());
        if let Some(r) = slot.resolved.get() {
            self.db.query(Stmt::new(
                "UPDATE complexes SET name = ? WHERE id = ?",
                vec![name.into(), Value::Int(r.id)],
            ))?;
        }
        Ok(())
    }

    /// Identify the complex by its module spec, creating its row if this save has none.
    ///
    /// The spec is what tells complexes in one save apart, and what
    /// [`construct_from_save`](crate::utils::construct_from_save) rebuilds the complex from. A
    /// complex never bound to a spec is stored under the spec `null`.
    pub fn bind_module_spec(&self, spec: &serde_json::Value) -> anyhow::Result<()> {
        self.resolve(Some(spec)).map(|_| ())
    }

    /// The complex this store belongs to, looking up or creating its row on first use.
    fn complex(&self) -> anyhow::Result<Resolved> {
        match &self.scope {
            Scope::Complex(slot) => match slot.resolved.get() {
                Some(r) => Ok(*r),
                None => self.resolve(None),
            },
            Scope::Map { complex, p, .. } => Ok(Resolved {
                id: *complex,
                p: *p,
            }),
        }
    }

    /// Find or create the row of the complex with spec `spec`, or the spec already bound if
    /// `None`, and bind this store to it.
    fn resolve(&self, spec: Option<&serde_json::Value>) -> anyhow::Result<Resolved> {
        let slot = self.slot()?;
        let mut binding = slot.binding.lock().unwrap();
        let spec = match spec {
            Some(s) => serde_json::to_string(s)?,
            None => match &binding.spec {
                Some(s) => s.clone(),
                None => "null".to_owned(),
            },
        };
        if let Some(r) = slot.resolved.get() {
            anyhow::ensure!(
                binding.spec.as_deref() == Some(spec.as_str()),
                "This save handle is already bound to a different complex"
            );
            return Ok(*r);
        }
        let kind = binding
            .kind
            .context("A complex must be bound to an algebra before its save is used")?;
        let (magic, prime, prefix) = binding.algebra.clone().unwrap();

        // Another writer may create the row between the select and the insert; the insert then
        // returns nothing and the select finds theirs.
        let mut retried = None;
        let id = loop {
            let rows = self.db.query(Stmt::new(
                "SELECT id, algebra_magic, algebra_prefix, prime FROM complexes WHERE kind = ? \
                 AND spec = ?",
                vec![kind.name().into(), spec.as_str().into()],
            ))?;
            if let Some(row) = rows.first() {
                let stored = row[1].int()? as u32;
                anyhow::ensure!(
                    stored == magic,
                    "Save {:?} holds this complex over a different algebra: stored magic \
                     {stored:#010x} ({} at p={}), expected magic {magic:#010x} ({prefix} at \
                     p={prime})",
                    self.db.path,
                    row[2].text()?,
                    row[3].int()?,
                );
                if let Some(name) = &binding.name {
                    self.db.query(Stmt::new(
                        "UPDATE complexes SET name = ? WHERE id = ?",
                        vec![name.as_str().into(), row[0].clone()],
                    ))?;
                }
                break row[0].int()?;
            }
            let rows = self.db.query(Stmt::new(
                "INSERT INTO complexes (kind, spec, algebra_prefix, prime, algebra_magic, name) \
                 VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING id",
                vec![
                    kind.name().into(),
                    spec.as_str().into(),
                    prefix.as_str().into(),
                    Value::Int(prime.into()),
                    Value::Int(magic.into()),
                    binding.name.as_deref().map_or(Value::Null, Value::from),
                ],
            ))?;
            if let Some(row) = rows.first() {
                break row[0].int()?;
            }
            anyhow::ensure!(
                retried.replace(true).is_none(),
                "Save {:?}: the complex row vanished while binding",
                self.db.path
            );
        };
        let resolved = Resolved {
            id,
            p: ValidPrime::new(prime),
        };
        binding.spec = Some(spec);
        let _ = slot.resolved.set(resolved);
        Ok(resolved)
    }

    /// The owner columns of this store's secondary rows.
    fn secondary_owner(&self) -> anyhow::Result<(i64, i64)> {
        Ok(match &self.scope {
            Scope::Complex(_) => (self.complex()?.id, 0),
            Scope::Map { complex, map, .. } => (*complex, *map),
        })
    }

    /// The id of the map this store is scoped to, or an error for a complex's store.
    fn map_id(&self) -> anyhow::Result<i64> {
        match &self.scope {
            Scope::Map { map, .. } => Ok(*map),
            Scope::Complex(_) => anyhow::bail!("This operation needs a map, not a complex"),
        }
    }

    // --- Generic row access ---

    /// Build a [`Key`] from its fields.
    fn key(tab: Tab, owner: i64, sub: i64, n: i32, s: i32, idx: i32) -> Key {
        Key {
            tab,
            owner,
            sub,
            n,
            s,
            idx,
        }
    }

    /// The row at `key`: a pending change if there is one, else the committed row.
    fn get_one(&self, key: Key) -> anyhow::Result<Option<Cell>> {
        match self.db.queue.pending(&key) {
            Some(Pending::Put(cell)) => return Ok(Some(cell)),
            Some(Pending::Deleted) => return Ok(None),
            None => {}
        }
        let rows = self.db.query(key.get_one())?;
        rows.first()
            .map(|r| rows::decode_row(r).map(|(_, c)| c))
            .transpose()
    }

    /// Every row of `key`'s bidegree, by `idx`: committed rows with pending changes on top.
    fn get_bidegree(&self, key: Key) -> anyhow::Result<BTreeMap<i32, Cell>> {
        // Take the pending changes first: a change committed after this snapshot is then in the
        // database by the time it is read.
        let pending = self.db.queue.pending_bidegree(&key);
        let mut out = BTreeMap::new();
        for row in self.db.query(key.get_bidegree())? {
            let (idx, cell) = rows::decode_row(&row)?;
            out.insert(idx, cell);
        }
        for (idx, p) in pending {
            match p {
                Pending::Put(cell) => out.insert(idx, cell),
                Pending::Deleted => out.remove(&idx),
            };
        }
        Ok(out)
    }

    /// The vectors at `key`'s bidegree if there is one for each of the `num_gens` generators, and
    /// each has length `dim` when that is given.
    fn vectors(
        &self,
        key: Key,
        num_gens: usize,
        dim: Option<usize>,
    ) -> anyhow::Result<Option<Vec<FpVector>>> {
        let p = self.complex()?.p;
        let cells = self.get_bidegree(key)?;
        if cells.len() != num_gens || !cells.keys().copied().eq(0..num_gens as i32) {
            if !cells.is_empty() {
                tracing::warn!(
                    "Save has {} of {num_gens} rows of {:?} at ({}, {}); recomputing",
                    cells.len(),
                    key.tab,
                    key.n,
                    key.s
                );
            }
            return Ok(None);
        }
        if let Some(dim) = dim
            && let Some(c) = cells.values().find(|c| c.dim != dim)
        {
            tracing::warn!(
                "Save has {:?} vectors of length {} at ({}, {}), expected {dim}; recomputing",
                key.tab,
                c.dim,
                key.n,
                key.s
            );
            return Ok(None);
        }
        cells
            .values()
            .map(|c| Ok(FpVector::from_bytes(p, c.dim, &mut &c.data[..])?))
            .collect::<anyhow::Result<_>>()
            .map(Some)
    }

    /// Queue `stmts` as one transaction, with `changes` visible to reads until it commits.
    fn enqueue(&self, stmts: Vec<Stmt>, changes: Vec<(Key, Pending)>) -> anyhow::Result<()> {
        self.db.queue.enqueue(stmts, changes)
    }

    /// Queue writes of `puts` and deletions of `deletes`, committed together after `before`.
    fn write_rows(
        &self,
        before: Vec<Stmt>,
        puts: Vec<(Key, Cell)>,
        deletes: Vec<Key>,
    ) -> anyhow::Result<()> {
        let mut stmts = before;
        let mut changes = Vec::with_capacity(puts.len() + deletes.len());
        for (key, cell) in puts {
            stmts.push(key.put(&cell));
            changes.push((key, Pending::Put(cell)));
        }
        for key in deletes {
            stmts.push(key.delete());
            changes.push((key, Pending::Deleted));
        }
        self.enqueue(stmts, changes)
    }

    // --- Resolution steps ---

    /// The key of the `bidegrees` row that marks the step at `b` done.
    fn bidegree_key(&self, b: Bidegree) -> anyhow::Result<Key> {
        Ok(Self::key(
            Tab::Bidegree,
            self.complex()?.id,
            0,
            b.n(),
            b.s(),
            -1,
        ))
    }

    /// The number of generators the step at `b` added, if it is saved.
    pub fn step_done(&self, b: Bidegree) -> anyhow::Result<Option<usize>> {
        let key = self.bidegree_key(b)?;
        match self.db.queue.pending(&key) {
            Some(Pending::Put(cell)) => return Ok(Some(cell.dim)),
            Some(Pending::Deleted) => return Ok(None),
            None => {}
        }
        let rows = self.db.query(Stmt::new(
            "SELECT num_gens FROM bidegrees WHERE complex = ? AND n = ? AND s = ?",
            vec![Value::Int(key.owner), b.n().into(), b.s().into()],
        ))?;
        rows.first().map(|r| Ok(r[0].int()? as usize)).transpose()
    }

    /// The saved step at `b`, reading augmentations too if `augmented`.
    pub fn step(&self, b: Bidegree, augmented: bool) -> anyhow::Result<Option<Step>> {
        let Some(num_gens) = self.step_done(b)? else {
            return Ok(None);
        };
        let id = self.complex()?.id;
        let read = |tab| {
            self.vectors(Self::key(tab, id, 0, b.n(), b.s(), 0), num_gens, None)?
                .with_context(|| format!("Save marks {b} done but lacks its {tab:?} rows"))
        };
        Ok(Some(Step {
            differentials: read(Tab::Generator)?,
            augmentations: if augmented {
                read(Tab::Augmentation)?
            } else {
                Vec::new()
            },
        }))
    }

    /// Queue the step at `b`.
    pub fn write_step(&self, b: Bidegree, step: StepWrite) -> anyhow::Result<()> {
        let id = self.complex()?.id;
        let num_gens = step.differentials.len();
        let bidegree_key = self.bidegree_key(b)?;
        let before = vec![Stmt::new(
            "INSERT INTO bidegrees (complex, n, s, num_gens, run) VALUES (?, ?, ?, ?, ?) ON \
             CONFLICT DO UPDATE SET num_gens = excluded.num_gens, run = excluded.run",
            vec![
                Value::Int(id),
                b.n().into(),
                b.s().into(),
                Value::Int(num_gens as i64),
                Value::Int(self.db.run),
            ],
        )];
        let key = |tab, idx| Self::key(tab, id, 0, b.n(), b.s(), idx);
        let mut puts: Vec<(Key, Cell)> = Vec::new();
        for (i, v) in step.differentials.iter().enumerate() {
            puts.push((key(Tab::Generator, i as i32), vector_cell(v)));
        }
        if let Some(aug) = &step.augmentations {
            anyhow::ensure!(aug.len() == num_gens, "one augmentation per generator");
            for (i, v) in aug.iter().enumerate() {
                puts.push((key(Tab::Augmentation, i as i32), vector_cell(v)));
            }
        }
        for (kind, data) in step.quasi_inverses {
            puts.push((key(Tab::Qi(kind), -1), blob_cell(data)));
        }
        let deletes: Vec<Key> = step
            .delete_kernel
            .map(|k| Self::key(Tab::Kernel, id, 0, k.n(), k.s(), -1))
            .into_iter()
            .collect();

        // The bidegree row is what marks the step done, so it joins the overlay too.
        let mut stmts = before;
        let mut changes = vec![(
            bidegree_key,
            Pending::Put(Cell {
                dim: num_gens,
                data: Arc::new([]),
            }),
        )];
        for (k, cell) in puts {
            stmts.push(k.put(&cell));
            changes.push((k, Pending::Put(cell)));
        }
        for k in deletes {
            stmts.push(Key::delete(&k));
            changes.push((k, Pending::Deleted));
        }
        self.enqueue(stmts, changes)
    }

    /// The saved kernel at `b`.
    pub fn kernel(&self, b: Bidegree) -> anyhow::Result<Option<Arc<[u8]>>> {
        let key = Self::key(Tab::Kernel, self.complex()?.id, 0, b.n(), b.s(), -1);
        Ok(self.get_one(key)?.map(|c| c.data))
    }

    /// Queue the kernel at `b`.
    pub fn write_kernel(&self, b: Bidegree, data: Vec<u8>) -> anyhow::Result<()> {
        let key = Self::key(Tab::Kernel, self.complex()?.id, 0, b.n(), b.s(), -1);
        self.write_rows(vec![], vec![(key, blob_cell(data))], vec![])
    }

    /// The saved quasi-inverse of `kind` at `b`.
    pub fn quasi_inverse(&self, kind: QiKind, b: Bidegree) -> anyhow::Result<Option<Arc<[u8]>>> {
        let key = Self::key(Tab::Qi(kind), self.complex()?.id, 0, b.n(), b.s(), -1);
        Ok(self.get_one(key)?.map(|c| c.data))
    }

    /// Start writing the Nassau quasi-inverse at `b`.
    pub fn nassau_qi_writer(
        &self,
        b: Bidegree,
        target_dim: u64,
        zero_mask_dim: u64,
        subalgebra_profile: &[u8],
    ) -> anyhow::Result<NassauQiWriter> {
        Ok(NassauQiWriter::new(
            self.clone(),
            b,
            target_dim,
            zero_mask_dim,
            subalgebra_profile,
        ))
    }

    /// Queue the Nassau quasi-inverse at `b` that a [`NassauQiWriter`] has finished.
    fn write_nassau_qi(&self, b: Bidegree, data: Vec<u8>) -> anyhow::Result<()> {
        // SQLite's default limit on one value. A quasi-inverse this large is cheaper to recompute
        // than to store anyway.
        const MAX_BLOB: usize = 1_000_000_000;
        if data.len() >= MAX_BLOB {
            tracing::warn!(
                "Not saving the {}-byte quasi-inverse at {b}; it will be recomputed on use",
                data.len()
            );
            return Ok(());
        }
        let key = Self::key(
            Tab::Qi(QiKind::Nassau),
            self.complex()?.id,
            0,
            b.n(),
            b.s(),
            -1,
        );
        self.write_rows(vec![], vec![(key, blob_cell(data))], vec![])
    }

    /// The saved Nassau quasi-inverse at `b`.
    pub fn nassau_qi_reader(&self, b: Bidegree) -> anyhow::Result<Option<NassauQiReader>> {
        self.quasi_inverse(QiKind::Nassau, b)?
            .map(NassauQiReader::new)
            .transpose()
    }

    /// Delete every saved quasi-inverse of `kind` at homological degree `s`, returning how many
    /// there were.
    #[cfg(test)]
    pub(crate) fn delete_quasi_inverses_at(&self, kind: QiKind, s: i32) -> anyhow::Result<usize> {
        self.flush()?;
        let rows = self.db.query(Stmt::new(
            "DELETE FROM quasi_inverses WHERE complex = ? AND kind = ? AND s = ? RETURNING n",
            vec![Value::Int(self.complex()?.id), kind.name().into(), s.into()],
        ))?;
        Ok(rows.len())
    }

    // --- Maps ---

    /// Open the chain map `name` out of this complex, creating it if needed.
    ///
    /// `target` is the target's store, if it is saved in the same database. Reopening a map with
    /// a different target or shift is an error.
    pub fn map(&self, name: &str, target: Option<&Self>, shift: Bidegree) -> anyhow::Result<Self> {
        self.open_map("chain_map", name, target, shift, None)
    }

    /// Open the chain homotopy `name` out of this complex, between the maps `left` and `right`.
    ///
    /// The maps are linked when both are saved in this database.
    pub fn homotopy(
        &self,
        name: &str,
        left: Option<&Self>,
        right: Option<&Self>,
        shift: Bidegree,
    ) -> anyhow::Result<Self> {
        let id = |m: Option<&Self>| match m {
            Some(m) if Arc::ptr_eq(&m.db, &self.db) => m.map_id().ok(),
            _ => None,
        };
        let pair = id(left).zip(id(right));
        self.open_map("chain_homotopy", name, None, shift, pair)
    }

    /// Open the map `name` of `kind` out of this complex, creating its row if needed, and check
    /// an existing row against `target` and `shift`.
    ///
    /// `pair` is the ids of the maps a homotopy is between.
    fn open_map(
        &self,
        kind: &'static str,
        name: &str,
        target: Option<&Self>,
        shift: Bidegree,
        pair: Option<(i64, i64)>,
    ) -> anyhow::Result<Self> {
        let source = self.complex()?;
        let target = match target {
            Some(t) if Arc::ptr_eq(&t.db, &self.db) => Some(t.complex()?.id),
            _ => None,
        };
        // As for complexes, a concurrent insert of the same map makes ours return nothing.
        let mut retried = None;
        let map = loop {
            let rows = self.db.query(Stmt::new(
                "SELECT id, kind, target, shift_n, shift_s FROM maps WHERE source = ? AND name = ?",
                vec![Value::Int(source.id), name.into()],
            ))?;
            if let Some(row) = rows.first() {
                let id = row[0].int()?;
                anyhow::ensure!(
                    row[1].text()? == kind
                        && (row[3].int()?, row[4].int()?) == (shift.n().into(), shift.s().into()),
                    "Save {:?} already has a {} named {name:?} with shift ({}, {}); refusing to \
                     reuse it as a {kind} with shift {shift}",
                    self.db.path,
                    row[1].text()?,
                    row[3].int()?,
                    row[4].int()?,
                );
                let stored_target = row[2].opt_int()?;
                anyhow::ensure!(
                    stored_target.is_none() || target.is_none() || stored_target == target,
                    "Save {:?} already has a map named {name:?} into a different complex",
                    self.db.path,
                );
                self.db.query(Stmt::new(
                    "UPDATE maps SET run = ?, target = coalesce(target, ?) WHERE id = ?",
                    vec![Value::Int(self.db.run), target.into(), Value::Int(id)],
                ))?;
                break id;
            }
            let rows = self.db.query(Stmt::new(
                "INSERT INTO maps (kind, source, target, shift_n, shift_s, name, left, right, \
                 run) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING id",
                vec![
                    kind.into(),
                    Value::Int(source.id),
                    target.into(),
                    shift.n().into(),
                    shift.s().into(),
                    name.into(),
                    pair.map(|p| p.0).into(),
                    pair.map(|p| p.1).into(),
                    Value::Int(self.db.run),
                ],
            ))?;
            if let Some(row) = rows.first() {
                break row[0].int()?;
            }
            anyhow::ensure!(
                retried.replace(true).is_none(),
                "Save {:?} refused map {name:?}: its pair of maps already has a homotopy under \
                 another name",
                self.db.path
            );
        };
        Ok(Self {
            db: Arc::clone(&self.db),
            scope: Scope::Map {
                complex: source.id,
                map,
                p: source.p,
            },
        })
    }

    /// Record how this map was built, or check it against the recorded provenance.
    pub fn set_provenance(&self, how: &Provenance) -> anyhow::Result<()> {
        let map = self.map_id()?;
        let (name, payload) = match how {
            Provenance::Class(c) => (
                "class",
                Value::Blob(c.iter().flat_map(|x| x.to_le_bytes()).collect()),
            ),
            Provenance::ModuleHom => ("module_hom", Value::Null),
        };
        let rows = self.db.query(Stmt::new(
            "SELECT how, payload FROM map_provenance WHERE map = ?",
            vec![Value::Int(map)],
        ))?;
        match rows.first() {
            Some(row) if row[0].text()? != "raw" => anyhow::ensure!(
                row[0].text()? == name && row[1] == payload,
                "Save {:?} holds this map built from a different {}; refusing to mix two lifts",
                self.db.path,
                row[0].text()?
            ),
            _ => {
                self.db.query(Stmt::new(
                    "INSERT INTO map_provenance (map, how, payload) VALUES (?, ?, ?) ON CONFLICT \
                     DO UPDATE SET how = excluded.how, payload = excluded.payload",
                    vec![Value::Int(map), name.into(), payload],
                ))?;
            }
        }
        Ok(())
    }

    /// The key of this map's value on generator `idx` at `b`.
    fn map_key(&self, b: Bidegree, idx: i32) -> anyhow::Result<Key> {
        Ok(Self::key(
            Tab::MapValue,
            self.map_id()?,
            0,
            b.n(),
            b.s(),
            idx,
        ))
    }

    /// The saved values of this map on the `num_gens` generators at `b`, if they all have
    /// length `dim`.
    pub fn map_values(
        &self,
        b: Bidegree,
        num_gens: usize,
        dim: usize,
    ) -> anyhow::Result<Option<Vec<FpVector>>> {
        self.vectors(self.map_key(b, 0)?, num_gens, Some(dim))
    }

    /// Queue the values of this map on the generators at `b`.
    pub fn write_map_values(&self, b: Bidegree, values: &[FpVector]) -> anyhow::Result<()> {
        let puts = values
            .iter()
            .enumerate()
            .map(|(i, v)| Ok((self.map_key(b, i as i32)?, vector_cell(v))))
            .collect::<anyhow::Result<_>>()?;
        self.write_rows(vec![], puts, vec![])
    }

    // --- Secondary lifts ---

    /// The key of this store's row of the secondary table `tab`.
    fn secondary_key(&self, tab: Tab, n: i32, s: i32, idx: i32) -> anyhow::Result<Key> {
        let (complex, map) = self.secondary_owner()?;
        Ok(Self::key(tab, complex, map, n, s, idx))
    }

    /// The saved secondary composite of the generator `g`.
    pub fn secondary_composite(&self, g: BidegreeGenerator) -> anyhow::Result<Option<Arc<[u8]>>> {
        let key = self.secondary_key(Tab::SecComposite, g.n(), g.s(), g.idx() as i32)?;
        Ok(self.get_one(key)?.map(|c| c.data))
    }

    /// Queue the secondary composite of `g`.
    pub fn write_secondary_composite(
        &self,
        g: BidegreeGenerator,
        data: Vec<u8>,
    ) -> anyhow::Result<()> {
        let key = self.secondary_key(Tab::SecComposite, g.n(), g.s(), g.idx() as i32)?;
        self.write_rows(vec![], vec![(key, blob_cell(data))], vec![])
    }

    /// The saved secondary intermediate of `g`.
    pub fn secondary_intermediate(&self, g: BidegreeGenerator) -> anyhow::Result<Option<FpVector>> {
        let p = self.complex()?.p;
        let key = self.secondary_key(Tab::SecIntermediate, g.n(), g.s(), g.idx() as i32)?;
        self.get_one(key)?
            .map(|c| Ok(FpVector::from_bytes(p, c.dim, &mut &c.data[..])?))
            .transpose()
    }

    /// Queue the secondary intermediate of `g`.
    pub fn write_secondary_intermediate(
        &self,
        g: BidegreeGenerator,
        v: &FpVector,
    ) -> anyhow::Result<()> {
        let key = self.secondary_key(Tab::SecIntermediate, g.n(), g.s(), g.idx() as i32)?;
        self.write_rows(vec![], vec![(key, vector_cell(v))], vec![])
    }

    /// Whether the secondary homotopy at `b` is saved.
    ///
    /// A bidegree's homotopies are written in one transaction, so any row means all of them.
    pub fn has_secondary_homotopy(&self, b: Bidegree) -> anyhow::Result<bool> {
        let key = self.secondary_key(Tab::SecHomotopy, b.n(), b.s(), 0)?;
        Ok(!self.get_bidegree(key)?.is_empty())
    }

    /// The saved secondary homotopies of the `num_gens` generators at `b`, if they all have length
    /// `dim`.
    pub fn secondary_homotopy(
        &self,
        b: Bidegree,
        num_gens: usize,
        dim: usize,
    ) -> anyhow::Result<Option<Vec<FpVector>>> {
        let key = self.secondary_key(Tab::SecHomotopy, b.n(), b.s(), 0)?;
        self.vectors(key, num_gens, Some(dim))
    }

    /// Queue the secondary homotopies at `b`, and delete the intermediates they consumed.
    pub fn write_secondary_homotopy(&self, b: Bidegree, rows: &[FpVector]) -> anyhow::Result<()> {
        let mut puts = Vec::with_capacity(rows.len());
        let mut deletes = Vec::with_capacity(rows.len());
        for (i, v) in rows.iter().enumerate() {
            puts.push((
                self.secondary_key(Tab::SecHomotopy, b.n(), b.s(), i as i32)?,
                vector_cell(v),
            ));
            deletes.push(self.secondary_key(Tab::SecIntermediate, b.n(), b.s(), i as i32)?);
        }
        self.write_rows(vec![], puts, deletes)
    }
}

/// Where, if anywhere, a complex or map saves its data.
#[derive(Debug, Default)]
pub enum SaveDirectory {
    #[default]
    None,
    Store(SaveStore),
}

impl SaveDirectory {
    /// Whether there is no save.
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// Whether there is a save.
    pub fn is_some(&self) -> bool {
        !self.is_none()
    }

    /// The save, if there is one.
    pub fn store(&self) -> Option<&SaveStore> {
        match self {
            Self::None => None,
            Self::Store(s) => Some(s),
        }
    }
}

impl TryFrom<Option<PathBuf>> for SaveDirectory {
    type Error = anyhow::Error;

    /// `None` means no save; `Some(path)` opens (or creates) the save at `path`.
    fn try_from(x: Option<PathBuf>) -> anyhow::Result<Self> {
        match x {
            None => Ok(Self::None),
            Some(p) => Ok(Self::Store(SaveStore::open(p)?)),
        }
    }
}

/// Read-only facts about the complexes in a save, for tools that inspect it.
#[derive(Debug, Clone)]
pub struct ComplexInfo {
    pub id: i64,
    pub kind: String,
    pub spec: serde_json::Value,
    pub algebra_prefix: String,
    pub name: Option<String>,
}

/// List the complexes in the save at `path`.
pub fn list_complexes(path: impl AsRef<Path>) -> anyhow::Result<Vec<ComplexInfo>> {
    let db = SaveDb::open(path.as_ref())?;
    db.query(Stmt::new(
        "SELECT id, kind, spec, algebra_prefix, name FROM complexes ORDER BY id",
        vec![],
    ))?
    .iter()
    .map(|r| {
        Ok(ComplexInfo {
            id: r[0].int()?,
            kind: r[1].text()?.to_owned(),
            spec: serde_json::from_str(r[2].text()?)?,
            algebra_prefix: r[3].text()?.to_owned(),
            name: r[4].opt_text()?.map(str::to_owned),
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store in `dir` bound to a test complex.
    fn open(dir: &Path) -> SaveStore {
        let store = SaveStore::open(dir).unwrap();
        store
            .bind_to_algebra(ComplexKind::Nassau, 0x1234, 2, "milnor")
            .unwrap();
        store
            .bind_module_spec(&serde_json::json!({"name": "test"}))
            .unwrap();
        store
    }

    /// The vector over F_2 with these entries.
    fn vector(entries: &[u32]) -> FpVector {
        FpVector::from_slice(ValidPrime::new(2), entries)
    }

    /// A step with these differentials and nothing else.
    fn step(vectors: &[&[u32]]) -> StepWrite {
        StepWrite {
            differentials: vectors.iter().map(|v| vector(v)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn steps_persist_across_reopening() {
        let dir = tempfile::TempDir::new().unwrap();
        let b = Bidegree::n_s(3, 2);
        {
            let store = open(dir.path());
            store
                .write_step(b, step(&[&[1, 0, 1], &[0, 1, 1]]))
                .unwrap();
            store.write_step(Bidegree::n_s(4, 2), step(&[])).unwrap();
        }
        let store = open(dir.path());
        let saved = store.step(b, false).unwrap().unwrap();
        assert_eq!(
            saved.differentials,
            vec![vector(&[1, 0, 1]), vector(&[0, 1, 1])]
        );
        assert_eq!(store.step_done(Bidegree::n_s(4, 2)).unwrap(), Some(0));
        assert_eq!(store.step_done(Bidegree::n_s(5, 2)).unwrap(), None);
    }

    #[test]
    fn reads_see_queued_writes() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = open(dir.path());
        let g = BidegreeGenerator::n_s(2, 1, 0);
        store
            .write_secondary_intermediate(g, &vector(&[1, 1]))
            .unwrap();
        // Well inside the commit interval, so this comes from the queue.
        assert_eq!(
            store.secondary_intermediate(g).unwrap(),
            Some(vector(&[1, 1]))
        );
        store
            .write_secondary_homotopy(g.degree(), &[vector(&[0, 1, 0])])
            .unwrap();
        assert_eq!(store.secondary_intermediate(g).unwrap(), None);
        assert!(store.has_secondary_homotopy(g.degree()).unwrap());
        store.flush().unwrap();
        assert_eq!(store.secondary_intermediate(g).unwrap(), None);
        assert_eq!(
            store.secondary_homotopy(g.degree(), 1, 3).unwrap(),
            Some(vec![vector(&[0, 1, 0])])
        );
        // A wrong length or generator count reads as missing.
        assert_eq!(store.secondary_homotopy(g.degree(), 1, 4).unwrap(), None);
        assert_eq!(store.secondary_homotopy(g.degree(), 2, 3).unwrap(), None);
    }

    #[test]
    fn large_rows_round_trip_compressed() {
        let dir = tempfile::TempDir::new().unwrap();
        let b = Bidegree::n_s(0, 1);
        let big: Vec<u32> = (0..100_000).map(|i| u32::from(i % 7 == 0)).collect();
        {
            let store = open(dir.path());
            store.write_step(b, step(&[&big])).unwrap();
        }
        let store = open(dir.path());
        let rows = store
            .db
            .query(Stmt::new("SELECT codec FROM generators", vec![]))
            .unwrap();
        assert_eq!(rows[0][0], Value::Int(1));
        assert_eq!(
            store.step(b, false).unwrap().unwrap().differentials,
            vec![vector(&big)]
        );
    }

    #[test]
    fn corruption_is_detected() {
        let dir = tempfile::TempDir::new().unwrap();
        let b = Bidegree::n_s(0, 1);
        let path = {
            let store = open(dir.path());
            store.write_step(b, step(&[&[1, 1, 0, 1]])).unwrap();
            store.path().to_owned()
        };
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("UPDATE generators SET data = x'0a00000000000000'", [])
            .unwrap();
        drop(conn);
        let err = open(dir.path()).step(b, false).unwrap_err();
        assert!(format!("{err:#}").contains("checksum mismatch"), "{err:#}");
    }

    #[test]
    fn a_second_process_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = open(dir.path());
        let err = local::LocalExec::open(store.path()).unwrap_err();
        assert!(err.to_string().contains("in use"), "{err}");
    }

    #[test]
    fn complexes_are_told_apart_by_spec_and_kind() {
        let dir = tempfile::TempDir::new().unwrap();
        let a = open(dir.path());
        let b = SaveStore::open(dir.path()).unwrap();
        b.bind_to_algebra(ComplexKind::Standard, 0x1234, 2, "milnor")
            .unwrap();
        b.bind_module_spec(&serde_json::json!({"name": "test"}))
            .unwrap();
        a.write_step(Bidegree::n_s(0, 1), step(&[&[1]])).unwrap();
        assert_eq!(b.step_done(Bidegree::n_s(0, 1)).unwrap(), None);

        let c = SaveStore::open(dir.path()).unwrap();
        c.bind_to_algebra(ComplexKind::Nassau, 0x9999, 2, "adem")
            .unwrap();
        let err = c
            .bind_module_spec(&serde_json::json!({"name": "test"}))
            .unwrap_err();
        assert!(err.to_string().contains("different algebra"), "{err}");
    }

    #[test]
    fn maps_check_their_identity() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = open(dir.path());
        let shift = Bidegree::n_s(0, 1);
        let h0 = store.map("h0", Some(&store), shift).unwrap();
        h0.set_provenance(&Provenance::Class(vec![1])).unwrap();
        h0.write_map_values(Bidegree::n_s(0, 1), &[vector(&[1])])
            .unwrap();

        let again = store.map("h0", Some(&store), shift).unwrap();
        again.set_provenance(&Provenance::Class(vec![1])).unwrap();
        assert_eq!(
            again.map_values(Bidegree::n_s(0, 1), 1, 1).unwrap(),
            Some(vec![vector(&[1])])
        );
        assert!(again.set_provenance(&Provenance::Class(vec![0])).is_err());
        assert!(store.map("h0", Some(&store), Bidegree::n_s(1, 1)).is_err());

        let h1 = store.map("h1", None, Bidegree::n_s(1, 1)).unwrap();
        let homotopy = store
            .homotopy("h0__h1", Some(&h0), Some(&h1), Bidegree::n_s(1, 2))
            .unwrap();
        let rows = store
            .db
            .query(Stmt::new(
                "SELECT left, right FROM maps WHERE id = ?",
                vec![Value::Int(homotopy.map_id().unwrap())],
            ))
            .unwrap();
        assert_eq!(
            rows[0],
            vec![
                Value::Int(h0.map_id().unwrap()),
                Value::Int(h1.map_id().unwrap())
            ]
        );
    }

    #[test]
    fn a_server_shares_the_save() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = remote::serve(dir.path(), "127.0.0.1:0", Some("127.0.0.1")).unwrap();
        let b = Bidegree::n_s(3, 2);
        {
            let store = open(dir.path());
            assert!(format!("{:?}", store.db.exec).contains("RemoteExec"));
            store.write_step(b, step(&[&[1, 0, 1]])).unwrap();
            let h0 = store.map("h0", Some(&store), Bidegree::n_s(0, 1)).unwrap();
            h0.write_map_values(b, &[vector(&[1])]).unwrap();
        }
        // A second client sees what the first committed.
        let store = open(dir.path());
        assert_eq!(store.step_done(b).unwrap(), Some(1));
        drop(store);

        drop(server);
        assert!(!remote::addr_path(&dir.path().join("save.db")).exists());
        let store = open(dir.path());
        assert!(format!("{:?}", store.db.exec).contains("LocalExec"));
        let h0 = store.map("h0", Some(&store), Bidegree::n_s(0, 1)).unwrap();
        assert_eq!(h0.map_values(b, 1, 1).unwrap(), Some(vec![vector(&[1])]));
    }

    #[test]
    fn a_dead_server_is_bypassed() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("save.db");
        // Nothing listens on port 1.
        std::fs::write(remote::addr_path(&db), "127.0.0.1:1\ntoken\n").unwrap();
        let store = open(dir.path());
        assert!(format!("{:?}", store.db.exec).contains("LocalExec"));
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let server = remote::serve(dir.path(), "127.0.0.1:0", Some("127.0.0.1")).unwrap();
        let db = dir.path().join("save.db");
        std::fs::write(remote::addr_path(&db), format!("{}\nguess\n", server.addr)).unwrap();
        // The server refuses the client and still holds the file.
        let err = SaveStore::open(dir.path()).unwrap_err();
        assert!(err.to_string().contains("in use"), "{err}");
    }
}
