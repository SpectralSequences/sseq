//! Convert a legacy zarr save directory into a SQLite save.
//!
//! ```text
//! cargo run --release --features zarr-migrate --example migrate_save -- \
//!     <zarr_dir> <save.db> [--keep-qi] [--max-stem N] [--check]
//! ```
//!
//! The resolution, its kernels and secondary lifts, and every map under `products/` and
//! `homotopies/` are converted. Standard resolutions keep their quasi-inverses, which lifting
//! needs; Nassau quasi-inverses are recomputed on demand and are only converted with `--keep-qi`.
//! `--max-stem` drops everything above a stem. `--check` then reads every converted row back
//! through the store, as a reloading resolution does, and compares it with the zarr data.
//!
//! The zarr layout did not record the dimensions of map values, nor the shift or target of a map,
//! so these are reconstructed on the assumption that every map is a self-map of the resolution
//! (true of products and of Lin's maps): the shift is read off the lowest bidegree the map is
//! defined on, and dimensions are counted from the generators. A map whose rows do not split into
//! vectors of those dimensions is skipped and reported, never written wrong. Homotopies need the
//! shifts of both maps, so a homotopy between maps that were skipped is skipped too, as are
//! secondary lifts of homotopies.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use algebra::Algebra;
use anyhow::Context;
use ext::{
    chain_complex::{ChainComplex, FreeChainComplex},
    save::{
        ComplexKind, QiKind, SaveStore, StepWrite,
        zarr::{NassauCommand, SaveKind, ZarrSaveStore},
    },
    utils::Config,
};
use fp::{prime::ValidPrime, vector::FpVector};
use serde::Deserialize;
use sseq::coordinates::{Bidegree, BidegreeGenerator};

const USAGE: &str = "usage: migrate_save <zarr_dir> <save.db> [--keep-qi] [--max-stem N] [--check]";

/// The top-level arrays and groups the converter knows.
const KNOWN: &[&str] = &[
    "zarr.json",
    "differential",
    "nassau_differential",
    "kernel",
    "augmentation_qi",
    "qi",
    "secondary_composite",
    "secondary_intermediate",
    "secondary_homotopy",
    "products",
    "homotopies",
];

/// The standard resolution's differential payload, as the zarr layout stored it.
#[derive(Deserialize)]
struct DifferentialPayload {
    num_gens: usize,
    #[allow(dead_code)]
    target_res_dimension: usize,
    #[allow(dead_code)]
    target_cc_dimension: usize,
    differentials: Vec<FpVector>,
    chain_maps: Vec<FpVector>,
}

/// Generator counts of the resolution, from which the dimension of each free module follows.
struct Dims {
    p: ValidPrime,
    algebra: Arc<algebra::SteenrodAlgebra>,
    gens: HashMap<(i32, i32), usize>,
    min_degree: i32,
}

impl Dims {
    /// The dimension of the free module `F_s` in degree `t`, if every generator below `t` is known.
    fn free(&self, s: i32, t: i32) -> Option<usize> {
        if s < 0 {
            return None;
        }
        let mut dim = 0;
        for t_gen in self.min_degree + s..=t {
            let n = *self.gens.get(&(s, t_gen))?;
            if n > 0 {
                dim += n * self.algebra.dimension(t - t_gen);
            }
        }
        Some(dim)
    }

    /// The generators at `b`.
    fn gens_at(&self, b: Bidegree) -> Option<usize> {
        self.gens.get(&(b.s(), b.t())).copied()
    }

    /// Split concatenated `FpVector::to_bytes` vectors of length `dim`, checking nothing is left.
    fn split(&self, data: &[u8], count: usize, dim: usize) -> anyhow::Result<Vec<FpVector>> {
        split(self.p, data, count, dim)
    }
}

/// Split concatenated `FpVector::to_bytes` vectors of length `dim`, checking nothing is left.
fn split(p: ValidPrime, data: &[u8], count: usize, dim: usize) -> anyhow::Result<Vec<FpVector>> {
    let mut cursor = data;
    let vectors = (0..count)
        .map(|_| FpVector::from_bytes(p, dim, &mut cursor))
        .collect::<std::io::Result<Vec<_>>>()?;
    anyhow::ensure!(
        cursor.is_empty(),
        "{} bytes left after {count} vectors of length {dim}",
        cursor.len()
    );
    Ok(vectors)
}

/// What a pass over the zarr data does with each row, and what it has seen.
#[derive(Default)]
struct Pass {
    /// Compare each row with the store instead of writing it.
    check: bool,
    /// Rows above this stem are dropped.
    max_stem: i32,
    rows: BTreeMap<&'static str, usize>,
    mismatches: Vec<String>,
    skipped: Vec<String>,
}

impl Pass {
    /// Add `n` to the count of `what` rows.
    fn count(&mut self, what: &'static str, n: usize) {
        *self.rows.entry(what).or_default() += n;
    }

    /// Record whether the stored row equals the zarr row.
    fn compare<T: PartialEq>(&mut self, what: &str, b: impl std::fmt::Display, stored: T, zarr: T) {
        if stored != zarr {
            self.mismatches.push(format!("{what} at {b}"));
        }
    }

    /// Call `f` on every row of `kind` in `zarr` within the stem bound.
    fn scan(
        &self,
        zarr: &ZarrSaveStore,
        kind: SaveKind,
        mut f: impl FnMut(&[i32], Vec<u8>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        zarr.scan(kind, self.max_stem, |c, data| {
            if c[0] <= self.max_stem {
                f(c, data)
            } else {
                Ok(())
            }
        })
    }
}

/// Convert the save, then check it if asked, exiting with status 2 if any row was skipped or
/// differs.
fn main() -> anyhow::Result<()> {
    ext::utils::init_logging()?;
    let mut args = std::env::args().skip(1);
    let (mut keep_qi, mut check, mut max_stem, mut paths) = (false, false, i32::MAX, vec![]);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--keep-qi" => keep_qi = true,
            "--check" => check = true,
            "--max-stem" => {
                max_stem = args.next().context(USAGE)?.parse().context(USAGE)?;
            }
            a if a.starts_with("--") => anyhow::bail!(USAGE),
            _ => paths.push(arg),
        }
    }
    let [src, dst] = &paths[..] else {
        anyhow::bail!(USAGE);
    };
    let src = PathBuf::from(src);
    anyhow::ensure!(src.join("zarr.json").exists(), "{src:?} is not a zarr save");

    let attrs = ZarrSaveStore::read_root_attributes(&src)?;
    let spec = attrs.get("module_spec").cloned();
    let prefix = attrs
        .get("algebra_prefix")
        .and_then(|v| v.as_str())
        .context("the save records no algebra")?
        .to_owned();
    let prime = attrs
        .get("prime")
        .and_then(|v| v.as_u64())
        .context("no prime")? as u32;
    let magic = attrs
        .get("algebra_magic")
        .and_then(|v| v.as_u64())
        .context("no algebra magic")? as u32;

    let standard = src.join("differential").exists();
    let nassau = src.join("nassau_differential").exists();
    let kind = match (standard, nassau) {
        (true, false) => ComplexKind::Standard,
        (false, true) => ComplexKind::Nassau,
        (true, true) => anyhow::bail!("{src:?} holds both a standard and a Nassau resolution"),
        (false, false) => anyhow::bail!("{src:?} holds no resolution"),
    };

    let zarr = ZarrSaveStore::create(&src)?;
    let store = SaveStore::open(dst)?;
    store.bind_to_algebra(kind, magic, prime, &prefix)?;
    match &spec {
        Some(spec) => store.bind_module_spec(spec)?,
        None => eprintln!("warning: the save records no module spec; storing it under `null`"),
    }
    if let Some(name) = attrs.get("complex_name").and_then(|v| v.as_str()) {
        store.set_complex_name(name)?;
    }

    let mut unknown = vec![];
    for entry in std::fs::read_dir(&src)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !KNOWN.contains(&name.as_str()) {
            unknown.push(format!("{name} (not a kind this converter knows)"));
        }
    }

    let p = ValidPrime::new(prime);
    let passes: &[bool] = if check { &[false, true] } else { &[false] };
    let mut failed = false;
    for &check in passes {
        let mut pass = Pass {
            check,
            max_stem,
            ..Default::default()
        };
        let start = std::time::Instant::now();
        run(
            &zarr,
            &store,
            kind,
            p,
            spec.as_ref(),
            &prefix,
            keep_qi,
            &mut pass,
        )?;
        if check {
            println!(
                "Checked {:?} against {src:?} in {:.0?}: {:?}",
                store.path(),
                start.elapsed(),
                pass.rows
            );
            if !pass.mismatches.is_empty() {
                failed = true;
                println!("{} MISMATCHES:", pass.mismatches.len());
                for m in pass.mismatches.iter().take(50) {
                    println!("  {m}");
                }
            }
        } else {
            store.verify()?;
            println!(
                "Converted {src:?} into {:?} in {:.0?}: {:?}",
                store.path(),
                start.elapsed(),
                pass.rows
            );
            pass.skipped.append(&mut unknown);
            if !pass.skipped.is_empty() {
                failed = true;
                println!("Skipped {}:", pass.skipped.len());
                for s in &pass.skipped {
                    println!("  {s}");
                }
            }
        }
    }
    if failed {
        std::process::exit(2);
    }
    Ok(())
}

/// One pass over everything in the zarr save.
#[allow(clippy::too_many_arguments)]
fn run(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    kind: ComplexKind,
    p: ValidPrime,
    spec: Option<&serde_json::Value>,
    prefix: &str,
    keep_qi: bool,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    let mut gens = HashMap::new();
    steps(zarr, store, kind, p, &mut gens, pass)?;
    let dims = spec.map(|spec| dims(spec, prefix, p, gens)).transpose()?;

    let (check, mut kernels, mut mismatches) = (pass.check, 0, vec![]);
    pass.scan(zarr, SaveKind::Kernel, |c, data| {
        let b = Bidegree::n_s(c[0], c[1]);
        kernels += 1;
        if !check {
            return store.write_kernel(b, data);
        }
        if store.kernel(b)?.as_deref() != Some(&data[..]) {
            mismatches.push(format!("kernel at {b}"));
        }
        Ok(())
    })?;
    pass.count("kernels", kernels);
    pass.mismatches.extend(mismatches);
    quasi_inverses(zarr, store, kind, p, keep_qi, pass)?;
    // A secondary resolution lifts with shift `(2, 0)` into the resolution itself.
    secondary(
        zarr,
        store,
        dims.as_ref(),
        Bidegree::s_t(2, 0),
        "the resolution",
        pass,
    )?;

    let mut shifts = HashMap::new();
    for name in subgroups(&zarr.group_fs_path().join("products"))? {
        match map(zarr, store, dims.as_ref(), &name, pass) {
            Ok(Some(shift)) => {
                shifts.insert(name, shift);
            }
            Ok(None) => {}
            Err(e) => pass.skipped.push(format!("map {name}: {e:#}")),
        }
    }
    for name in subgroups(&zarr.group_fs_path().join("homotopies"))? {
        if let Err(e) = homotopy(zarr, store, dims.as_ref(), &name, &shifts, pass) {
            pass.skipped.push(format!("homotopy {name}: {e:#}"));
        }
    }
    Ok(())
}

/// The names of the zarr groups directly under `dir`.
fn subgroups(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    if dir.exists() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().join("zarr.json").exists() {
                out.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Count the generators of the resolution at `s = 0` (which a Nassau save does not store) by
/// resolving that row afresh, and take the algebra from it.
fn dims(
    spec: &serde_json::Value,
    prefix: &str,
    p: ValidPrime,
    mut gens: HashMap<(i32, i32), usize>,
) -> anyhow::Result<Dims> {
    let max_t = gens.keys().map(|&(_, t)| t).max().unwrap_or(0) + 1;
    let config: Config = (spec.clone(), prefix).try_into()?;
    let res = ext::utils::construct_standard::<false, _, _>(config, None)?;
    res.compute_through_bidegree(Bidegree::s_t(0, max_t));
    let min_degree = res.min_degree();
    for t in min_degree..=max_t {
        gens.insert((0, t), res.number_of_gens_in_bidegree(Bidegree::s_t(0, t)));
    }
    let algebra = res.algebra();
    algebra.compute_basis(max_t - min_degree + 1);
    Ok(Dims {
        p,
        algebra,
        gens,
        min_degree,
    })
}

/// Convert the resolution steps, recording the generator count of each bidegree in `gens`.
fn steps(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    kind: ComplexKind,
    p: ValidPrime,
    gens: &mut HashMap<(i32, i32), usize>,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    let mut mismatches = vec![];
    let check = pass.check;
    let mut steps = 0;
    let mut step = |b: Bidegree, write: StepWrite, augmented: bool| -> anyhow::Result<()> {
        gens.insert((b.s(), b.t()), write.differentials.len());
        steps += 1;
        if !check {
            return store.write_step(b, write);
        }
        let stored = store.step(b, augmented)?;
        let same = stored.is_some_and(|s| {
            s.differentials == write.differentials
                && (!augmented || Some(&s.augmentations) == write.augmentations.as_ref())
        });
        if !same {
            mismatches.push(format!("step at {b}"));
        }
        Ok(())
    };
    match kind {
        ComplexKind::Standard => pass.scan(zarr, SaveKind::Differential, |c, data| {
            let b = Bidegree::n_s(c[0], c[1]);
            let payload: DifferentialPayload = bitcode::deserialize(&data)
                .with_context(|| format!("malformed differential at {b}"))?;
            anyhow::ensure!(
                payload.differentials.len() == payload.num_gens
                    && payload.chain_maps.len() == payload.num_gens,
                "differential at {b} has the wrong number of rows"
            );
            step(
                b,
                StepWrite {
                    differentials: payload.differentials,
                    augmentations: Some(payload.chain_maps),
                    ..Default::default()
                },
                true,
            )
        })?,
        ComplexKind::Nassau => pass.scan(zarr, SaveKind::NassauDifferential, |c, data| {
            let b = Bidegree::n_s(c[0], c[1]);
            anyhow::ensure!(data.len() >= 16, "differential at {b} lacks its header");
            let header = |i: usize| u64::from_le_bytes(data[8 * i..8 * i + 8].try_into().unwrap());
            let (num_gens, dim) = (header(0) as usize, header(1) as usize);
            let differentials = split(p, &data[16..], num_gens, dim)
                .with_context(|| format!("differential at {b}"))?;
            step(
                b,
                StepWrite {
                    differentials,
                    ..Default::default()
                },
                false,
            )
        })?,
    }
    pass.count("steps", steps);
    pass.mismatches.extend(mismatches);
    Ok(())
}

/// Convert the augmentation quasi-inverses, and the resolution's own quasi-inverses when they
/// are kept.
fn quasi_inverses(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    kind: ComplexKind,
    p: ValidPrime,
    keep_qi: bool,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    let check = pass.check;
    let mut mismatches = vec![];
    let mut count = 0;
    let (mut nassau_count, mut nassau_missing) = (0, vec![]);
    let mut put = |qi: QiKind, b: Bidegree, data: Vec<u8>| -> anyhow::Result<()> {
        count += 1;
        if !check {
            return store.write_quasi_inverse(qi, b, data);
        }
        if store.quasi_inverse(qi, b)?.as_deref() != Some(&data[..]) {
            mismatches.push(format!("{qi:?} quasi-inverse at {b}"));
        }
        Ok(())
    };
    pass.scan(zarr, SaveKind::AugmentationQi, |c, data| {
        put(QiKind::Augmentation, Bidegree::n_s(c[0], c[1]), data)
    })?;
    if kind == ComplexKind::Standard || keep_qi {
        for b in zarr.qi_bidegrees()? {
            if b.n() > pass.max_stem {
                continue;
            }
            if kind == ComplexKind::Standard {
                if let Some(reader) = zarr.stream_res_qi(b, p)? {
                    let qi = reader.into_quasi_inverse()?;
                    put(QiKind::Res, b, bitcode::serialize(&qi)?)?;
                }
            } else if let Some(reader) = zarr.nassau_qi_reader(b)? {
                let mut w = store.nassau_qi_writer(
                    b,
                    reader.target_dim(),
                    reader.zero_mask_dim(),
                    reader.subalgebra_profile(),
                )?;
                for command in reader {
                    match command? {
                        NassauCommand::Signature(sig) => w.write_signature(&sig)?,
                        NassauCommand::Fix => w.write_fix()?,
                        NassauCommand::Pivot {
                            col,
                            lift_bytes,
                            image_bytes,
                        } => w.write_pivot_bytes(col, &lift_bytes, &image_bytes)?,
                    }
                }
                // A Nassau quasi-inverse is re-encoded, so the check compares presence only.
                if check {
                    if store.quasi_inverse(QiKind::Nassau, b)?.is_none() {
                        nassau_missing.push(format!("missing Nassau quasi-inverse at {b}"));
                    }
                } else {
                    w.finish()?;
                }
                nassau_count += 1;
            }
        }
    }
    mismatches.extend(nassau_missing);
    pass.count("quasi_inverses", count + nassau_count);
    pass.mismatches.extend(mismatches);
    Ok(())
}

/// Convert the secondary lift stored in `zarr` (the resolution's, or a map's subgroup) into
/// `store`.
///
/// The homotopies were stored without their lengths, which are those of the free module at
/// `b - lift_shift - (0, 1)`.
fn secondary(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    lift_shift: Bidegree,
    what: &str,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    let check = pass.check;
    let mut mismatches = vec![];
    let mut count = 0;
    pass.scan(zarr, SaveKind::SecondaryComposite, |c, data| {
        let g = BidegreeGenerator::n_s(c[0], c[1], c[2] as usize);
        count += 1;
        if !check {
            return store.write_secondary_composite(g, data);
        }
        if store.secondary_composite(g)?.as_deref() != Some(&data[..]) {
            mismatches.push(format!("secondary composite of {what} at {g}"));
        }
        Ok(())
    })?;
    pass.scan(zarr, SaveKind::SecondaryIntermediate, |c, data| {
        let g = BidegreeGenerator::n_s(c[0], c[1], c[2] as usize);
        let dims = dims.context("secondary intermediates need the module spec")?;
        let dim = u64::from_le_bytes(data[..8].try_into()?) as usize;
        let v = FpVector::from_bytes(dims.p, dim, &mut &data[8..])?;
        count += 1;
        if !check {
            return store.write_secondary_intermediate(g, &v);
        }
        if store.secondary_intermediate(g)? != Some(v) {
            mismatches.push(format!("secondary intermediate of {what} at {g}"));
        }
        Ok(())
    })?;
    pass.scan(zarr, SaveKind::SecondaryHomotopy, |c, data| {
        let b = Bidegree::n_s(c[0], c[1]);
        let dims = dims.with_context(|| {
            format!("secondary homotopies of {what} need the module spec to split")
        })?;
        let target = b - lift_shift - Bidegree::s_t(0, 1);
        let (Some(n), Some(dim)) = (dims.gens_at(b), dims.free(target.s(), target.t())) else {
            anyhow::bail!("unknown dimensions for the secondary homotopy of {what} at {b}");
        };
        let rows = dims
            .split(&data, n, dim)
            .with_context(|| format!("secondary homotopy of {what} at {b}"))?;
        count += rows.len();
        if !check {
            return store.write_secondary_homotopy(b, &rows);
        }
        if store.secondary_homotopy(b, n, dim)? != Some(rows) {
            mismatches.push(format!("secondary homotopy of {what} at {b}"));
        }
        Ok(())
    })?;
    pass.count("secondary", count);
    pass.mismatches.extend(mismatches);
    Ok(())
}

/// Read every chain-map row of a zarr subgroup, keyed by `(s, n)` of the source.
fn rows(
    zarr: &ZarrSaveStore,
    kind: SaveKind,
    pass: &Pass,
) -> anyhow::Result<BTreeMap<(i32, i32), Vec<u8>>> {
    let mut out = BTreeMap::new();
    pass.scan(zarr, kind, |c, data| {
        out.insert((c[1], c[0]), data);
        Ok(())
    })?;
    Ok(out)
}

/// Split each row of a map into vectors, given the bidegree its values land in.
fn split_rows(
    dims: &Dims,
    rows: &BTreeMap<(i32, i32), Vec<u8>>,
    target_of: impl Fn(Bidegree) -> Bidegree,
) -> anyhow::Result<Vec<(Bidegree, Vec<FpVector>)>> {
    rows.iter()
        .map(|(&(s, n), data)| {
            let b = Bidegree::n_s(n, s);
            let target = target_of(b);
            let (Some(count), Some(dim)) = (dims.gens_at(b), dims.free(target.s(), target.t()))
            else {
                anyhow::bail!("unknown dimensions at {b}");
            };
            Ok((
                b,
                dims.split(data, count, dim)
                    .with_context(|| format!("at {b}"))?,
            ))
        })
        .collect()
}

/// Write the values of a map, or compare them with the stored ones.
fn put_values(
    map: &SaveStore,
    dims: &Dims,
    values: &[(Bidegree, Vec<FpVector>)],
    target_of: impl Fn(Bidegree) -> Bidegree,
    what: &str,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    for (b, v) in values {
        if pass.check {
            let target = target_of(*b);
            let dim = dims.free(target.s(), target.t()).unwrap();
            let stored = map.map_values(*b, v.len(), dim)?;
            pass.compare(what, b, stored.as_ref(), Some(v));
        } else {
            map.write_map_values(*b, v)?;
        }
    }
    pass.count("map_rows", values.len());
    Ok(())
}

/// Convert the map `products/{name}`, returning its inferred shift.
fn map(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    name: &str,
    pass: &mut Pass,
) -> anyhow::Result<Option<Bidegree>> {
    let dims = dims.context("maps need the module spec to split their rows")?;
    let sub = zarr.subgroup(&format!("products/{name}"))?;
    let rows = rows(&sub, SaveKind::ChainMap, pass)?;
    let Some(&(s, n)) = rows.keys().next() else {
        return Ok(None);
    };
    // The lowest row maps onto the bottom generator of `F_0`.
    let bottom = (dims.min_degree..)
        .take(1024)
        .find(|&t| dims.gens.get(&(0, t)).is_some_and(|&g| g > 0))
        .context("no generators at s = 0")?;
    let shift = Bidegree::s_t(s, Bidegree::n_s(n, s).t() - bottom);
    let values = split_rows(dims, &rows, |b| b - shift)?;

    let map = store.map(name, Some(store), shift)?;
    put_values(&map, dims, &values, |b| b - shift, name, pass)?;
    secondary(
        &sub,
        &map,
        Some(dims),
        shift + Bidegree::s_t(1, 0),
        name,
        pass,
    )?;
    pass.count("maps", 1);
    Ok(Some(shift))
}

/// Convert the homotopy `homotopies/{left}__{right}`.
fn homotopy(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    name: &str,
    shifts: &HashMap<String, Bidegree>,
    pass: &mut Pass,
) -> anyhow::Result<()> {
    let dims = dims.context("homotopies need the module spec to split their rows")?;
    let (left, right) = name
        .split_once("__")
        .context("not named `{left}__{right}`")?;
    let (Some(&l), Some(&r)) = (shifts.get(left), shifts.get(right)) else {
        anyhow::bail!("needs the shifts of {left} and {right}, which were not converted");
    };
    let sub = zarr.subgroup(&format!("homotopies/{name}"))?;
    let shift = l + r;
    let target_of = |b: Bidegree| b + Bidegree::s_t(1, 0) - shift;
    let values = split_rows(dims, &rows(&sub, SaveKind::ChainHomotopy, pass)?, target_of)?;
    let has_secondary = [
        SaveKind::SecondaryComposite,
        SaveKind::SecondaryIntermediate,
        SaveKind::SecondaryHomotopy,
    ]
    .iter()
    .any(|k| sub.group_fs_path().join(k.name()).exists());
    anyhow::ensure!(
        !has_secondary,
        "converting secondary lifts of homotopies is not supported"
    );

    let left = store.map(left, Some(store), l)?;
    let right = store.map(right, Some(store), r)?;
    let h = store.homotopy(name, Some(&left), Some(&right), shift)?;
    put_values(&h, dims, &values, target_of, name, pass)?;
    pass.count("homotopies", 1);
    Ok(())
}
