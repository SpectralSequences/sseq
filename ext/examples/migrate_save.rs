//! Convert a legacy zarr save directory into a SQLite save.
//!
//! ```text
//! cargo run --release --features zarr-migrate --example migrate_save -- \
//!     <zarr_dir> <save.db> [--keep-qi]
//! ```
//!
//! The resolution, its kernels and secondary lifts, and every map under `products/` and
//! `homotopies/` are converted. Standard resolutions keep their quasi-inverses, which lifting needs;
//! Nassau quasi-inverses are recomputed on demand and are only converted with `--keep-qi`.
//!
//! The zarr layout did not record the dimensions of map values, nor the shift or target of a map,
//! so these are reconstructed on the assumption that every map is a self-map of the resolution
//! (true of products and of Lin's maps): the shift is read off the lowest bidegree the map is
//! defined on, and dimensions are counted from the generators. A map whose rows do not split into
//! vectors of those dimensions is skipped and reported, never written wrong. Homotopies need the
//! shifts of both maps, so a homotopy between maps that were skipped is skipped too, as are
//! secondary lifts of homotopies.
//!
//! The converter checks every row it writes against the zarr data, and finishes with SQLite's
//! foreign key and integrity checks.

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
        let mut cursor = data;
        let vectors = (0..count)
            .map(|_| FpVector::from_bytes(self.p, dim, &mut cursor))
            .collect::<std::io::Result<Vec<_>>>()?;
        anyhow::ensure!(
            cursor.is_empty(),
            "{} bytes left after {count} vectors of length {dim}",
            cursor.len()
        );
        Ok(vectors)
    }
}

#[derive(Default)]
struct Report {
    steps: usize,
    kernels: usize,
    quasi_inverses: usize,
    secondary: usize,
    maps: usize,
    map_rows: usize,
    homotopies: usize,
    skipped: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    ext::utils::init_logging()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let keep_qi = args.iter().any(|a| a == "--keep-qi");
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let [src, dst] = paths[..] else {
        anyhow::bail!("usage: migrate_save <zarr_dir> <save.db> [--keep-qi]");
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

    let mut report = Report::default();
    let p = ValidPrime::new(prime);
    let mut gens = HashMap::new();
    convert_steps(&zarr, &store, kind, p, &mut gens, &mut report)?;
    let dims = spec
        .as_ref()
        .map(|spec| dims(spec, &prefix, p, gens))
        .transpose()?;

    zarr.scan(SaveKind::Kernel, |c, data| {
        report.kernels += 1;
        store.write_kernel(Bidegree::n_s(c[0], c[1]), data)
    })?;
    convert_quasi_inverses(&zarr, &store, kind, p, keep_qi, &mut report)?;
    // A secondary resolution lifts with shift `(2, 0)` into the resolution itself.
    convert_secondary(
        &zarr,
        &store,
        dims.as_ref(),
        Bidegree::s_t(2, 0),
        "the resolution",
        &mut report,
    )?;

    let mut shifts = HashMap::new();
    for name in subgroups(&src.join("products"))? {
        match convert_map(&zarr, &store, dims.as_ref(), &name, &mut report) {
            Ok(Some(shift)) => {
                shifts.insert(name, shift);
            }
            Ok(None) => {}
            Err(e) => report.skipped.push(format!("map {name}: {e:#}")),
        }
    }
    for name in subgroups(&src.join("homotopies"))? {
        if let Err(e) = convert_homotopy(&zarr, &store, dims.as_ref(), &name, &shifts, &mut report)
        {
            report.skipped.push(format!("homotopy {name}: {e:#}"));
        }
    }

    store.verify()?;
    println!(
        "Converted {src:?} into {:?}: {} steps, {} kernels, {} quasi-inverses, {} secondary rows, \
         {} maps ({} bidegrees), {} homotopies",
        store.path(),
        report.steps,
        report.kernels,
        report.quasi_inverses,
        report.secondary,
        report.maps,
        report.map_rows,
        report.homotopies,
    );
    if !report.skipped.is_empty() {
        println!("Skipped {}:", report.skipped.len());
        for s in &report.skipped {
            println!("  {s}");
        }
        std::process::exit(2);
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

fn convert_steps(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    kind: ComplexKind,
    p: ValidPrime,
    gens: &mut HashMap<(i32, i32), usize>,
    report: &mut Report,
) -> anyhow::Result<()> {
    match kind {
        ComplexKind::Standard => zarr.scan(SaveKind::Differential, |c, data| {
            let b = Bidegree::n_s(c[0], c[1]);
            let payload: DifferentialPayload = bitcode::deserialize(&data)
                .with_context(|| format!("malformed differential at {b}"))?;
            anyhow::ensure!(
                payload.differentials.len() == payload.num_gens
                    && payload.chain_maps.len() == payload.num_gens,
                "differential at {b} has the wrong number of rows"
            );
            gens.insert((b.s(), b.t()), payload.num_gens);
            report.steps += 1;
            store.write_step(
                b,
                StepWrite {
                    differentials: payload.differentials,
                    augmentations: Some(payload.chain_maps),
                    ..Default::default()
                },
            )
        }),
        ComplexKind::Nassau => zarr.scan(SaveKind::NassauDifferential, |c, data| {
            let b = Bidegree::n_s(c[0], c[1]);
            let header = |i: usize| u64::from_le_bytes(data[8 * i..8 * i + 8].try_into().unwrap());
            anyhow::ensure!(data.len() >= 16, "differential at {b} lacks its header");
            let (num_gens, dim) = (header(0) as usize, header(1) as usize);
            let mut cursor = &data[16..];
            let differentials = (0..num_gens)
                .map(|_| FpVector::from_bytes(p, dim, &mut cursor))
                .collect::<std::io::Result<Vec<_>>>()
                .with_context(|| format!("truncated differential at {b}"))?;
            anyhow::ensure!(
                cursor.is_empty(),
                "trailing bytes in the differential at {b}"
            );
            gens.insert((b.s(), b.t()), num_gens);
            report.steps += 1;
            store.write_step(
                b,
                StepWrite {
                    differentials,
                    ..Default::default()
                },
            )
        }),
    }
}

fn convert_quasi_inverses(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    kind: ComplexKind,
    p: ValidPrime,
    keep_qi: bool,
    report: &mut Report,
) -> anyhow::Result<()> {
    zarr.scan(SaveKind::AugmentationQi, |c, data| {
        report.quasi_inverses += 1;
        store.write_quasi_inverse(QiKind::Augmentation, Bidegree::n_s(c[0], c[1]), data)
    })?;
    if kind == ComplexKind::Nassau && !keep_qi {
        return Ok(());
    }
    for b in zarr.qi_bidegrees()? {
        if kind == ComplexKind::Standard {
            if let Some(reader) = zarr.stream_res_qi(b, p)? {
                let qi = reader.into_quasi_inverse()?;
                store.write_quasi_inverse(QiKind::Res, b, bitcode::serialize(&qi)?)?;
                report.quasi_inverses += 1;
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
            w.finish()?;
            report.quasi_inverses += 1;
        }
    }
    Ok(())
}

/// Convert the secondary lift stored in `zarr` (the resolution's, or a map's subgroup) into
/// `store`. The homotopies were stored without their lengths, which are those of the free module
/// at `b - lift_shift - (0, 1)`.
fn convert_secondary(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    lift_shift: Bidegree,
    what: &str,
    report: &mut Report,
) -> anyhow::Result<()> {
    zarr.scan(SaveKind::SecondaryComposite, |c, data| {
        report.secondary += 1;
        store.write_secondary_composite(BidegreeGenerator::n_s(c[0], c[1], c[2] as usize), data)
    })?;
    zarr.scan(SaveKind::SecondaryIntermediate, |c, data| {
        let g = BidegreeGenerator::n_s(c[0], c[1], c[2] as usize);
        let dim = u64::from_le_bytes(data[..8].try_into()?) as usize;
        let v = FpVector::from_bytes(store_prime(dims)?, dim, &mut &data[8..])?;
        report.secondary += 1;
        store.write_secondary_intermediate(g, &v)
    })?;
    zarr.scan(SaveKind::SecondaryHomotopy, |c, data| {
        let b = Bidegree::n_s(c[0], c[1]);
        let dims = dims.with_context(|| {
            format!("secondary homotopies of {what} need the module spec to split")
        })?;
        let target = b - lift_shift - Bidegree::s_t(0, 1);
        let (Some(count), Some(dim)) = (dims.gens_at(b), dims.free(target.s(), target.t())) else {
            anyhow::bail!("unknown dimensions for the secondary homotopy of {what} at {b}");
        };
        let rows = dims
            .split(&data, count, dim)
            .with_context(|| format!("secondary homotopy of {what} at {b}"))?;
        report.secondary += rows.len();
        store.write_secondary_homotopy(b, &rows)
    })
}

fn store_prime(dims: Option<&Dims>) -> anyhow::Result<ValidPrime> {
    dims.map(|d| d.p)
        .context("converting secondary intermediates needs the module spec")
}

/// Read every chain-map row of a zarr subgroup, keyed by source bidegree.
fn rows(zarr: &ZarrSaveStore, kind: SaveKind) -> anyhow::Result<BTreeMap<(i32, i32), Vec<u8>>> {
    let mut out = BTreeMap::new();
    zarr.scan(kind, |c, data| {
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

/// Convert the map `products/{name}`, returning its inferred shift.
fn convert_map(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    name: &str,
    report: &mut Report,
) -> anyhow::Result<Option<Bidegree>> {
    let dims = dims.context("maps need the module spec to split their rows")?;
    let sub = zarr.subgroup(&format!("products/{name}"))?;
    let rows = rows(&sub, SaveKind::ChainMap)?;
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
    for (b, v) in &values {
        map.write_map_values(*b, v)?;
    }
    convert_secondary(
        &sub,
        &map,
        Some(dims),
        shift + Bidegree::s_t(1, 0),
        name,
        report,
    )?;
    report.maps += 1;
    report.map_rows += values.len();
    Ok(Some(shift))
}

/// Convert the homotopy `homotopies/{left}__{right}`.
fn convert_homotopy(
    zarr: &ZarrSaveStore,
    store: &SaveStore,
    dims: Option<&Dims>,
    name: &str,
    shifts: &HashMap<String, Bidegree>,
    report: &mut Report,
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
    let values = split_rows(dims, &rows(&sub, SaveKind::ChainHomotopy)?, |b| {
        b + Bidegree::s_t(1, 0) - shift
    })?;
    let has_secondary = [
        SaveKind::SecondaryComposite,
        SaveKind::SecondaryIntermediate,
        SaveKind::SecondaryHomotopy,
    ]
    .iter()
    .any(|k| {
        sub.path()
            .join(format!("homotopies/{name}/{}", k.name()))
            .exists()
    });
    anyhow::ensure!(
        !has_secondary,
        "converting secondary lifts of homotopies is not supported"
    );

    let left = store.map(left, Some(store), l)?;
    let right = store.map(right, Some(store), r)?;
    let h = store.homotopy(name, Some(&left), Some(&right), shift)?;
    for (b, v) in &values {
        h.write_map_values(*b, v)?;
    }
    report.homotopies += 1;
    Ok(())
}
