//! Minimal resolutions by [Nassau's algorithm](https://arxiv.org/abs/1910.04063).

use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock, Mutex, mpsc},
};

use algebra::{
    Algebra, combinatorics,
    milnor_algebra::{MilnorAlgebra, MilnorBasisElement, MilnorProfile, PPart, PPartEntry},
    module::{
        FreeModule, GeneratorData, Module, ZeroModule,
        homomorphism::{FreeModuleHomomorphism, FullModuleHomomorphism, ModuleHomomorphism},
    },
};
use anyhow::anyhow;
use fp::{
    matrix::{AugmentedMatrix, Matrix, QuasiInverse, Subspace},
    prime::{Prime, ValidPrime},
    vector::{FpSlice, FpSliceMut, FpVector},
};
use itertools::{Either, Itertools};
use once::OnceBiVec;
use sseq::coordinates::{Bidegree, BidegreeGenerator};

use crate::{
    chain_complex::{AugmentedChainComplex, ChainComplex, FiniteChainComplex, FreeChainComplex},
    save::{ComplexKind, NassauCommand, NassauQiWriter, SaveDirectory, StepWrite},
    utils::parallel::ParallelGuard,
};

/// See [`resolution::SenderData`](../resolution/struct.SenderData.html). This differs by not having the `new` field.
struct SenderData {
    b: Bidegree,
    retry: bool,
    sender: mpsc::Sender<Self>,
}

impl SenderData {
    pub(crate) fn send(b: Bidegree, sender: mpsc::Sender<Self>) {
        sender
            .send(Self {
                b,
                retry: false,
                sender: sender.clone(),
            })
            .unwrap()
    }

    pub(crate) fn send_retry(b: Bidegree, sender: mpsc::Sender<Self>) {
        tracing::info!(%b, "retrying");
        sender
            .send(Self {
                b,
                retry: true,
                sender: sender.clone(),
            })
            .unwrap()
    }
}

const MAX_NEW_GENS: usize = 10;

/// Candidate subalgebras whose top degree exceeds this are never applicable in practice.
const MAX_TOP_DEGREE: i32 = 10_000;

/// A finite sub-Hopf-algebra `B` of the algebra being resolved over, the subalgebra of [Nassau's
/// algorithm](https://arxiv.org/abs/1910.04063).
struct Subalgebra {
    algebra: MilnorAlgebra,
    /// The top degree of `algebra`, which exists because it is finite.
    top_degree: i32,
}

impl Subalgebra {
    /// The sub-Hopf-algebra of `ambient`'s kind with the given profile, if that is valid and
    /// finite.
    fn new(ambient: &MilnorAlgebra, profile: MilnorProfile) -> Option<Self> {
        let algebra = ambient.with_profile(profile)?;
        let top_degree = algebra.top_degree()?;
        Some(Self {
            algebra,
            top_degree,
        })
    }

    /// The trivial subalgebra of `ambient`, the ground field.
    fn trivial(ambient: &MilnorAlgebra) -> Self {
        Self {
            algebra: ambient.ground_field(),
            top_degree: 0,
        }
    }

    /// The dimension of the subalgebra, saturating at `u64::MAX`.
    fn dimension(&self) -> u64 {
        self.algebra.total_dimension().unwrap()
    }

    /// The candidates for the subalgebra `B` of [Nassau's
    /// algorithm](https://arxiv.org/abs/1910.04063) that lie in `ambient`, in increasing order of
    /// size, starting with the trivial subalgebra.
    ///
    /// At the polynomial shape at `p = 2` these are the profiles of [`SubalgebraIterator`]. At the
    /// exterior shape they are the `A(n)` and the $E(Q_0, \dots, Q_n)$, which share the slope of
    /// $A(n)$ but apply slightly sooner. At the polynomial shape at odd primes there are none
    /// besides the trivial one, since we know no vanishing line there.
    fn candidates(ambient: &MilnorAlgebra) -> Vec<Self> {
        let mut profiles = Vec::new();
        if ambient.has_exterior() {
            for n in 0..combinatorics::MAX_TAU as u32 {
                let q_part = u32::MAX >> (u32::BITS - 1 - n);
                profiles.push((vec![], q_part));
                if n as usize <= combinatorics::MAX_XI {
                    profiles.push(((1..=n).rev().collect(), q_part));
                }
            }
        } else if ambient.prime() == 2 {
            profiles.extend(
                SubalgebraIterator::new()
                    .take_while(|profile| profile.len() <= combinatorics::MAX_XI)
                    .map(|profile| (profile.into_iter().map(PPartEntry::from).collect(), 0)),
            );
        }

        let profile = |(p_part, q_part)| MilnorProfile {
            truncated: true,
            q_part,
            p_part,
        };
        std::iter::once(Self::trivial(ambient))
            .chain(
                profiles
                    .into_iter()
                    .map_while(|b| Self::new(ambient, profile(b)))
                    .take_while(|b| b.top_degree <= MAX_TOP_DEGREE)
                    .filter(|b| b.algebra.is_subalgebra_of(ambient)),
            )
            .collect()
    }

    /// Whether `b` is in the vanishing region of `self`, where the algorithm applies.
    fn is_applicable(&self, b: Bidegree) -> bool {
        let slope = self.algebra.vanishing_slope().unwrap();
        b.t() as i64 >= slope * (b.s() as i64 + 1) + self.top_degree as i64
    }

    /// Give a list of basis elements in degree `degree` that has signature `signature`, i.e. whose
    /// component in `self` is `signature`.
    ///
    /// Only basis elements coming from generators of degree strictly less than `max_gen_degree` are
    /// considered; `None` imposes no restriction. Because generators are laid out in increasing
    /// degree, a restricted result is a prefix of the unrestricted one; see
    /// [`Resolution::step_resolution_with_subalgebra`] for why we restrict.
    fn signature_mask<'a>(
        &'a self,
        algebra: &'a MilnorAlgebra,
        module: &'a FreeModule<MilnorAlgebra>,
        degree: i32,
        signature: &'a MilnorBasisElement,
        max_gen_degree: Option<i32>,
    ) -> impl Iterator<Item = usize> + 'a {
        let gens = module
            .iter_gen_offsets([degree])
            .take_while(move |gen_data| max_gen_degree.is_none_or(|bound| gen_data.gen_deg < bound))
            .map(
                move |GeneratorData {
                          gen_deg,
                          start: [offset],
                          ..
                      }| (degree - gen_deg, offset),
            );

        if let Some(mask) = self.algebra.packed_component_mask() {
            // At this shape the p-part table is the basis.
            let value = signature.p_part.bits();
            Either::Left(gens.flat_map(move |(op_deg, offset)| {
                algebra
                    .ppart_table(op_deg)
                    .iter()
                    .enumerate()
                    .filter_map(move |(n, op)| (op.bits() & mask == value).then_some(offset + n))
            }))
        } else {
            Either::Right(gens.flat_map(move |(op_deg, offset)| {
                (0..algebra.dimension(op_deg))
                    .filter(move |&n| {
                        self.algebra
                            .has_component(&algebra.basis_element_from_index(op_deg, n), signature)
                    })
                    .map(move |n| offset + n)
            }))
        }
    }

    /// Get the matrix of a free module homomorphism when restricted to the subquotient given by the
    /// signature.
    ///
    /// Only generators of the target of degree strictly less than `target_max_gen_degree` are used
    /// (see [`Subalgebra::signature_mask`]).
    fn signature_matrix(
        &self,
        hom: &FreeModuleHomomorphism<FreeModule<MilnorAlgebra>>,
        degree: i32,
        signature: &MilnorBasisElement,
        target_max_gen_degree: i32,
    ) -> Matrix {
        let p = hom.prime();
        let source = hom.source();
        let target = hom.target();
        let algebra = target.algebra();
        let target_degree = degree - hom.degree_shift();

        let target_mask: Vec<usize> = self
            .signature_mask(
                &algebra,
                &target,
                target_degree,
                signature,
                Some(target_max_gen_degree),
            )
            .collect();

        let source_mask: Vec<usize> = self
            .signature_mask(&algebra, &source, degree, signature, None)
            .collect();

        let mut scratch = FpVector::new(
            p,
            target.dimension_from_gens_below(target_degree, target_max_gen_degree),
        );
        let mut result = Matrix::new(p, source_mask.len(), target_mask.len());

        for (mut row, &masked_index) in std::iter::zip(result.iter_mut(), &source_mask) {
            scratch.set_to_zero();
            hom.apply_to_basis_element_restricted(scratch.as_slice_mut(), 1, degree, masked_index);

            row.add_masked(scratch.as_slice(), 1, &target_mask);
        }
        result
    }

    /// The nonzero signatures of `self` with a representative in degree at most `degree`, which are
    /// its basis elements, in degree order.
    ///
    /// Products raise the signature of their right factor, and the degree order is a linear
    /// extension of that order (Lemma 2.4).
    fn signatures(&self, degree: i32) -> impl Iterator<Item = MilnorBasisElement> + '_ {
        let algebra = &self.algebra;
        algebra.compute_basis(std::cmp::min(degree, self.top_degree));
        (1..=std::cmp::min(degree, self.top_degree)).flat_map(move |t| {
            (0..algebra.dimension(t)).map(move |idx| algebra.basis_element_from_index(t, idx))
        })
    }

    /// Encode the profile of `self` for the save store, which is all
    /// [`Subalgebra::from_store_profile`] needs to recover it.
    ///
    /// This is one byte per p-part entry, followed at the exterior shape by the little-endian
    /// bytes of the q-part, so that the encoding at the polynomial shape does not depend on it.
    fn to_store_profile(&self) -> Vec<u8> {
        let profile = self.algebra.profile();
        let mut bytes: Vec<u8> = profile.p_part.iter().map(|&entry| entry as u8).collect();
        if self.algebra.has_exterior() {
            bytes.extend_from_slice(&profile.q_part.to_le_bytes());
        }
        bytes
    }

    /// Recover a subalgebra of `ambient` from [`Subalgebra::to_store_profile`].
    fn from_store_profile(ambient: &MilnorAlgebra, bytes: &[u8]) -> anyhow::Result<Self> {
        let (p_part, q_part) = if ambient.has_exterior() {
            let split = bytes
                .len()
                .checked_sub(4)
                .ok_or_else(|| anyhow!("subalgebra profile has no q-part"))?;
            let (p_part, q_part) = bytes.split_at(split);
            (p_part, u32::from_le_bytes(q_part.try_into().unwrap()))
        } else {
            (bytes, 0)
        };
        // The packed p-part has no entry past `PPart::MAX_LEN`, so a longer profile cannot be
        // matched against one. This is the only place a profile is built from outside data.
        anyhow::ensure!(
            p_part.len() <= PPart::MAX_LEN,
            "profile length {} exceeds {}",
            p_part.len(),
            PPart::MAX_LEN
        );
        let profile = MilnorProfile {
            truncated: true,
            q_part,
            p_part: p_part
                .iter()
                .map(|&entry| PPartEntry::from(entry))
                .collect(),
        };
        Self::new(ambient, profile).ok_or_else(|| anyhow!("not a finite subalgebra"))
    }

    /// Encode a signature of `self` for the save store: one `u16` per entry of the profile's
    /// p-part, followed at the exterior shape by the q-part as two `u16`s, low half first.
    fn signature_to_store(&self, signature: &MilnorBasisElement) -> Vec<u16> {
        let len = self.algebra.profile().p_part.len();
        let mut words: Vec<u16> = (0..len).map(|i| signature.p_part.get(i) as u16).collect();
        if self.algebra.has_exterior() {
            words.push(signature.q_part as u16);
            words.push((signature.q_part >> 16) as u16);
        }
        words
    }

    /// Decode a signature of `self` written by [`Subalgebra::signature_to_store`].
    fn signature_from_store(&self, words: &[u16]) -> anyhow::Result<MilnorBasisElement> {
        let len = self.algebra.profile().p_part.len();
        let expected = len + if self.algebra.has_exterior() { 2 } else { 0 };
        anyhow::ensure!(
            words.len() == expected,
            "signature has {} entries, expected {expected}",
            words.len()
        );
        let p_part: Vec<PPartEntry> = words[..len].iter().map(|&x| x as PPartEntry).collect();
        let q_part = if self.algebra.has_exterior() {
            u32::from(words[len]) | (u32::from(words[len + 1]) << 16)
        } else {
            0
        };
        let mut signature = MilnorBasisElement {
            q_part,
            p_part: PPart::try_from_slice(&p_part)
                .ok_or_else(|| anyhow!("signature entry too large"))?,
            degree: 0,
        };
        self.algebra.compute_degree(&mut signature);
        Ok(signature)
    }
}

/// The signature of the elements of `B` itself, which is the unit.
fn zero_signature() -> MilnorBasisElement {
    MilnorBasisElement::default()
}

impl std::fmt::Display for Subalgebra {
    /// Write the name of the subalgebra; see [`MilnorAlgebra`]'s `Display`.
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.algebra.fmt(out)
    }
}

/// An iterator through the p-part profiles of an increasing sequence of subalgebras at the
/// polynomial shape at `p = 2`, from `A(0)` up through each `A(n)`. See
/// [`Subalgebra::candidates`].
struct SubalgebraIterator {
    current: Vec<u8>,
}

impl SubalgebraIterator {
    fn new() -> Self {
        Self { current: vec![] }
    }
}

impl Iterator for SubalgebraIterator {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current.is_empty() || self.current[0] == self.current.len() as u8 {
            // We are at F_2 or at A(n) where n = self.current.len() - 1.
            self.current.push(1);
        } else if let Some((_, entry)) = self
            .current
            .iter_mut()
            .rev()
            .enumerate()
            .find(|(idx, entry)| **entry == *idx as u8)
        {
            // We find the first entry that can be incremented and increment it
            *entry += 1;
        }
        Some(self.current.clone())
    }
}

/// The default of [`Resolution::save_quasi_inverse`]: set by `EXT_NASSAU_SAVE_QI`.
static SAVE_QI: LazyLock<bool> = LazyLock::new(|| std::env::var_os("EXT_NASSAU_SAVE_QI").is_some());

/// Force `apply_quasi_inverse` to recompute rather than read a saved quasi-inverse, even when one
/// exists in the store. Used to measure the recompute cost in isolation.
static RECOMPUTE_QI: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("EXT_NASSAU_RECOMPUTE_QI").is_some());

/// Destination of the commands of a quasi-inverse: the save's [`NassauQiWriter`] during resolution,
/// or an in-memory queue when [`RecomputeReader`] regenerates a quasi-inverse on demand.
trait QiSink {
    /// Start the block of `signature`, encoded by [`Subalgebra::signature_to_store`].
    fn write_signature(&mut self, signature: &[u16]) -> anyhow::Result<()>;

    /// Record that column `col` of the target lifts to `lift`, whose image is `image`.
    fn write_pivot(&mut self, col: u64, lift: FpSlice, image: FpSlice) -> anyhow::Result<()>;
}

impl QiSink for NassauQiWriter {
    /// Forward to [`NassauQiWriter::write_signature`].
    fn write_signature(&mut self, signature: &[u16]) -> anyhow::Result<()> {
        Self::write_signature(self, signature)
    }

    /// Forward to [`NassauQiWriter::write_pivot`].
    fn write_pivot(&mut self, col: u64, lift: FpSlice, image: FpSlice) -> anyhow::Result<()> {
        Self::write_pivot(self, col, lift, image)
    }
}

impl<W: QiSink + ?Sized> QiSink for &mut W {
    /// Forward to `W`.
    fn write_signature(&mut self, signature: &[u16]) -> anyhow::Result<()> {
        (**self).write_signature(signature)
    }

    /// Forward to `W`.
    fn write_pivot(&mut self, col: u64, lift: FpSlice, image: FpSlice) -> anyhow::Result<()> {
        (**self).write_pivot(col, lift, image)
    }
}

/// The in-memory sink yields exactly the [`NassauCommand`]s that [`NassauQiReader`] would parse
/// back from the store, so the apply loop consumes both through the same code path.
///
/// [`NassauQiReader`]: crate::save::NassauQiReader
impl QiSink for VecDeque<NassauCommand> {
    /// Queue a [`NassauCommand::Signature`].
    fn write_signature(&mut self, signature: &[u16]) -> anyhow::Result<()> {
        self.push_back(NassauCommand::Signature(signature.to_vec()));
        Ok(())
    }

    /// Queue a [`NassauCommand::Pivot`], serialising the vectors as the store does.
    fn write_pivot(&mut self, col: u64, lift: FpSlice, image: FpSlice) -> anyhow::Result<()> {
        let mut lift_bytes = Vec::new();
        lift.to_owned().to_bytes(&mut lift_bytes)?;
        let mut image_bytes = Vec::new();
        image.to_owned().to_bytes(&mut image_bytes)?;
        self.push_back(NassauCommand::Pivot {
            col,
            lift_bytes,
            image_bytes,
        });
        Ok(())
    }
}

/// A resolution of a bounded module over a [`MilnorAlgebra`] using Nassau's algorithm.
///
/// This aims to have an API similar to that of
/// [`resolution::Resolution`](crate::resolution::Resolution). From an API point of view, the main
/// difference between the two is that this is a chain complex over [`MilnorAlgebra`] over
/// [`SteenrodAlgebra`](algebra::SteenrodAlgebra).
///
/// The algebra can have either [shape](algebra::milnor_algebra::MilnorShape), any prime and any
/// profile. The exterior shape at `p = 2` is $A^{\mathbb{C}}/\tau$, and at odd primes the
/// classical algebra. Both need the `odd-primes` feature, without which basis elements compare by
/// their p-part alone.
pub struct Resolution<M: ZeroModule<Algebra = MilnorAlgebra>> {
    lock: Mutex<()>,
    name: String,
    /// The top degree of the module. A subalgebra applies to the module above its own vanishing
    /// line shifted by this.
    max_degree: i32,
    /// See [`Subalgebra::candidates`].
    subalgebras: Vec<Subalgebra>,
    modules: OnceBiVec<Arc<FreeModule<MilnorAlgebra>>>,
    zero_module: Arc<FreeModule<MilnorAlgebra>>,
    differentials: OnceBiVec<Arc<FreeModuleHomomorphism<FreeModule<MilnorAlgebra>>>>,
    target: Arc<FiniteChainComplex<M>>,
    chain_maps: OnceBiVec<Arc<FreeModuleHomomorphism<M>>>,
    save_dir: SaveDirectory,
    /// Whether to save quasi-inverses as well as differentials.
    ///
    /// They are orders of magnitude larger than the differentials, and `apply_quasi_inverse`
    /// recomputes a missing one on demand (see `RecomputeReader`), so saving them only trades
    /// space for the time of that recomputation.
    pub save_quasi_inverse: bool,
    /// How many times the quasi-inverse at each bidegree was recomputed, for tests.
    #[cfg(test)]
    pub(crate) qi_recomputes: dashmap::DashMap<Bidegree, usize>,
}

impl<M: ZeroModule<Algebra = MilnorAlgebra>> Resolution<M> {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: String) {
        // Record the label in the save store (if any) so that the save is self-describing. Best-effort and purely informational — the module spec written by
        // `bind_module_spec` is what actually guards loading.
        if !name.is_empty()
            && let Some(store) = self.save_dir.store()
            && let Err(e) = store.set_complex_name(&name)
        {
            tracing::warn!("Failed to record complex name in save store: {e}");
        }
        self.name = name;
    }

    pub fn new(module: Arc<M>) -> Self {
        Self::new_with_save(module, None).unwrap()
    }

    pub fn new_with_save(
        module: Arc<M>,
        save_dir: impl TryInto<SaveDirectory, Error: Into<anyhow::Error>>,
    ) -> anyhow::Result<Self> {
        let save_dir = save_dir.try_into().map_err(Into::into)?;
        let max_degree = module
            .max_degree()
            .ok_or_else(|| anyhow!("Nassau's algorithm requires a bounded module"))?;
        let target = Arc::new(FiniteChainComplex::ccdz(module));
        if let Some(store) = save_dir.store() {
            let algebra = target.algebra();
            store.bind_to_algebra(
                ComplexKind::Nassau,
                algebra.magic(),
                algebra.prime().as_u32(),
                algebra.prefix(),
            )?;
        }

        Ok(Self {
            lock: Mutex::new(()),
            zero_module: Arc::new(FreeModule::new(target.algebra(), "F_{-1}".to_string(), 0)),
            subalgebras: Subalgebra::candidates(&target.algebra()),
            name: String::new(),
            modules: OnceBiVec::new(0),
            differentials: OnceBiVec::new(0),
            chain_maps: OnceBiVec::new(0),
            target,
            max_degree,
            save_dir,
            save_quasi_inverse: *SAVE_QI,
            #[cfg(test)]
            qi_recomputes: dashmap::DashMap::new(),
        })
    }

    fn add_generators(&self, b: Bidegree, num_new_gens: usize) {
        let gen_names = (0..num_new_gens)
            .map(|idx| format!("x_{:#}", BidegreeGenerator::new(b, idx)))
            .collect();
        self.module(b.s())
            .add_generators(b.t(), num_new_gens, Some(gen_names));
    }

    /// This function prepares the Resolution object to perform computations up to the
    /// specified s degree. It does *not* perform any computations by itself. It simply lengthens
    /// the `OnceVec`s `modules`, `chain_maps`, etc. to the right length.
    fn extend_through_degree(&self, max_s: i32) {
        let min_degree = self.min_degree();

        self.modules.extend(max_s, |i| {
            Arc::new(FreeModule::new(
                Arc::clone(&self.algebra()),
                format!("F{i}"),
                min_degree,
            ))
        });

        self.differentials.extend(0, |_| {
            Arc::new(FreeModuleHomomorphism::new(
                Arc::clone(&self.modules[0]),
                Arc::clone(&self.zero_module),
                0,
            ))
        });

        self.differentials.extend(max_s, |i| {
            Arc::new(FreeModuleHomomorphism::new(
                Arc::clone(&self.modules[i]),
                Arc::clone(&self.modules[i - 1]),
                0,
            ))
        });

        self.chain_maps.extend(max_s, |i| {
            Arc::new(FreeModuleHomomorphism::new(
                Arc::clone(&self.modules[i]),
                self.target.module(i),
                0,
            ))
        });
    }

    #[tracing::instrument(skip_all)]
    fn write_qi<W: QiSink>(
        w: &mut Option<W>,
        scratch: &mut FpVector,
        subalgebra: &Subalgebra,
        signature: &MilnorBasisElement,
        next_mask: &[usize],
        full_matrix: &Matrix,
        masked_matrix: &AugmentedMatrix<2>,
    ) -> anyhow::Result<()> {
        let w = match w {
            Some(w) => w,
            None => return Ok(()),
        };

        let pivots = &masked_matrix.pivots()[0..masked_matrix.end[0]];
        if !pivots.iter().any(|&x| x >= 0) {
            return Ok(());
        }

        // Emit a signature command if non-zero.
        if signature.q_part != 0 || !signature.p_part.is_empty() {
            w.write_signature(&subalgebra.signature_to_store(signature))?;
        }

        // Emit one pivot command per non-trivial pivot row.
        for (col, &row) in pivots.iter().enumerate() {
            if row < 0 {
                continue;
            }
            let preimage = masked_matrix.row_segment(row as usize, 1, 1);
            scratch.set_scratch_vector_size(preimage.len());
            scratch.as_slice_mut().assign(preimage);
            // The lift slice we want to write is `scratch.as_slice()` here;
            // we have to capture it before reusing `scratch` for the image.
            let lift_vec = scratch.clone();

            scratch.set_scratch_vector_size(full_matrix.columns());
            for (i, c) in preimage.iter_nonzero() {
                scratch.as_slice_mut().add(full_matrix.row(i), c);
            }
            w.write_pivot(
                next_mask[col] as u64,
                lift_vec.as_slice(),
                scratch.as_slice(),
            )?;
        }

        Ok(())
    }

    /// Queue the differentials of the generators added at `b`.
    fn write_differential(&self, b: Bidegree, num_new_gens: usize) -> anyhow::Result<()> {
        if let Some(store) = self.save_dir.store() {
            let differentials = (0..num_new_gens)
                .map(|n| self.differential(b.s()).output(b.t(), n).clone())
                .collect();
            store.write_step(
                b,
                StepWrite {
                    differentials,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    }

    #[tracing::instrument(skip(self), fields(%b, %subalgebra, num_new_gens, density))]
    fn step_resolution_with_subalgebra(
        &self,
        b: Bidegree,
        subalgebra: &Subalgebra,
    ) -> anyhow::Result<()> {
        let end = || {
            tracing::Span::current().record("num_new_gens", self.number_of_gens_in_bidegree(b));
            tracing::Span::current().record(
                "density",
                self.differentials[b.s()].differential_density(b.t()) * 100.0,
            );
        };

        let p = self.prime();
        let mut scratch = FpVector::new(p, 0);

        let target = &*self.modules[b.s() - 1];
        let algebra = target.algebra();

        // We compute this bidegree treating the target `C_{b.s() - 1}` as if it had no generators
        // of degree `>= b.t()`, and `C_{b.s() - 2}` as if it had none of degree `>= b.t() - 1`.
        // By minimality this loses no information (the differentials we care about land in the
        // radical, hence in strictly lower-degree generators), and it makes the computation depend
        // only on data that is frozen once `(b.s() - 1, b.t() - 1)` and `(b.s(), b.t() - 1)` have
        // been committed. This is what lets [`Self::compute_through_stem`] compute `(b.s(), b.t())`
        // concurrently with `(b.s() - 1, b.t())`, which is adding those degree-`b.t()` generators.
        let target_bound = b.t();
        let next_bound = b.t() - 1;

        let zero_sig = zero_signature();
        let target_dim = target.dimension_from_gens_below(b.t(), target_bound);
        let target_mask: Vec<usize> = subalgebra
            .signature_mask(&algebra, target, b.t(), &zero_sig, Some(target_bound))
            .collect();
        let target_masked_dim = target_mask.len();

        let next = &self.modules[b.s() - 2];
        next.compute_basis(b.t());
        let next_dim = next.dimension_from_gens_below(b.t(), next_bound);

        let mut f = if self.save_quasi_inverse
            && let Some(store) = self.save_dir.store()
        {
            Some(store.nassau_qi_writer(
                b - Bidegree::s_t(1, 0),
                next_dim as u64,
                target_masked_dim as u64,
                &subalgebra.to_store_profile(),
            )?)
        } else {
            None
        };

        let guard = tracing::info_span!("step", signature = ?zero_sig).entered();
        let next_mask: Vec<usize> = subalgebra
            .signature_mask(&algebra, next, b.t(), &zero_sig, Some(next_bound))
            .collect();
        let next_masked_dim = next_mask.len();

        let full_matrix = {
            let _guard = ParallelGuard::new();
            self.differentials[b.s() - 1].get_partial_matrix_restricted(
                b.t(),
                &target_mask,
                next_dim,
            )
        };
        let mut masked_matrix =
            AugmentedMatrix::new(p, target_masked_dim, [next_masked_dim, target_masked_dim]);

        masked_matrix
            .segment(0, 0)
            .add_masked(&full_matrix, &next_mask);
        masked_matrix.segment(1, 1).add_identity();
        masked_matrix.row_reduce();
        let kernel = masked_matrix.compute_kernel();

        Self::write_qi(
            &mut f,
            &mut scratch,
            subalgebra,
            &zero_sig,
            &next_mask,
            &full_matrix,
            &masked_matrix,
        )?;

        // The quasi-inverse is always computed on the restricted (degree `< b.t()`) target basis,
        // so from the point of view of a later `apply_quasi_inverse` it was computed with
        // "incomplete information": the differentials on the degree-`b.t()` generators of the
        // target were not available. We flag this unconditionally so the lift is corrected using
        // those differentials once they are known.
        if let Some(f) = &mut f {
            f.write_fix()?;
        }

        // Compute image
        let mut n =
            subalgebra.signature_matrix(&self.differentials[b.s()], b.t(), &zero_sig, target_bound);
        n.row_reduce();
        let next_row = n.rows();

        let num_new_gens = n.extend_image(0, n.columns(), &kernel, 0).len();

        if b.t() < b.s() {
            assert_eq!(num_new_gens, 0, "Adding generators at {b}");
        }

        self.add_generators(b, num_new_gens);

        let mut xs = vec![FpVector::new(p, target_dim); num_new_gens];
        let mut dxs = vec![FpVector::new(p, next_dim); num_new_gens];

        for ((x, x_masked), dx) in xs
            .iter_mut()
            .zip_eq(n.iter().skip(next_row))
            .zip_eq(&mut dxs)
        {
            x.as_slice_mut().add_unmasked(x_masked, 1, &target_mask);
            for (i, c) in x_masked.iter_nonzero() {
                dx.as_slice_mut().add(full_matrix.row(i), c);
            }
        }

        // Now add correction terms
        let mut target_mask: Vec<usize> = Vec::new();
        let mut next_mask: Vec<usize> = Vec::new();

        drop(guard);

        for signature in subalgebra.signatures(b.t()) {
            let _guard = tracing::info_span!("step", ?signature).entered();
            target_mask.clear();
            next_mask.clear();
            target_mask.extend(subalgebra.signature_mask(
                &algebra,
                target,
                b.t(),
                &signature,
                Some(target_bound),
            ));
            next_mask.extend(subalgebra.signature_mask(
                &algebra,
                next,
                b.t(),
                &signature,
                Some(next_bound),
            ));

            let full_matrix = {
                let _guard = ParallelGuard::new();
                self.differentials[b.s() - 1].get_partial_matrix_restricted(
                    b.t(),
                    &target_mask,
                    next_dim,
                )
            };

            let mut masked_matrix =
                AugmentedMatrix::new(p, target_mask.len(), [next_mask.len(), target_mask.len()]);
            masked_matrix
                .segment(0, 0)
                .add_masked(&full_matrix, &next_mask);
            masked_matrix.segment(1, 1).add_identity();
            masked_matrix.row_reduce();

            let qi = masked_matrix.compute_quasi_inverse();
            let pivots = qi.pivots().unwrap();
            let preimage = qi.preimage();

            for (x, dx) in xs.iter_mut().zip(&mut dxs) {
                // Subtract a preimage of this signature's component of `dx`.
                scratch.set_scratch_vector_size(target_mask.len());
                let mut row = 0;
                for (i, &v) in next_mask.iter().enumerate() {
                    if pivots[i] < 0 {
                        continue;
                    }
                    let c = dx.entry(v);
                    if c != 0 {
                        scratch.as_slice_mut().add(preimage.row(row), p - c);
                    }
                    row += 1;
                }
                for (i, c) in scratch.iter_nonzero() {
                    x.add_basis_element(target_mask[i], c);
                    dx.as_slice_mut().add(full_matrix.row(i), c);
                }
            }
            Self::write_qi(
                &mut f,
                &mut scratch,
                subalgebra,
                &signature,
                &next_mask,
                &full_matrix,
                &masked_matrix,
            )?;
        }
        for dx in &dxs {
            assert!(dx.is_zero(), "dx non-zero at {b}");
        }
        self.differential(b.s()).add_generators_from_rows(b.t(), xs);

        end();

        if let Some(w) = f {
            w.finish()?;
        }

        self.write_differential(b, num_new_gens)?;
        Ok(())
    }

    /// Whether `b` needs an ordinary step, which takes the module into account: `s = 0` maps onto
    /// it and `s = 1` hits the kernel of that map. Further up, the kernel to hit is that of the
    /// differential alone, which Nassau's algorithm computes.
    fn is_ordinary(&self, b: Bidegree) -> bool {
        b.s() <= 1
    }

    /// The ordinary minimal resolution step, as in [`crate::resolution::Resolution`], except
    /// that the kernel of `(s - 1, t)` is recomputed rather than stored.
    fn step_ordinary(&self, b: Bidegree) -> anyhow::Result<()> {
        let p = self.prime();
        let t = b.t();
        if b.s() == 0 {
            self.zero_module.extend_by_zero(t);
        }
        self.target.compute_through_bidegree(b);

        let source = &self.modules[b.s()];
        let target_cc = self.target.module(b.s());
        let differential = &self.differentials[b.s()];
        let chain_map = &self.chain_maps[b.s()];
        let target_res = differential.target();

        target_cc.compute_basis(t);
        target_res.compute_basis(t);
        let source_dim = source.dimension(t);
        let target_cc_dim = target_cc.dimension(t);
        let target_res_dim = target_res.dimension(t);

        // Both targets are zero, as at `s = 0` above the module's top degree: there is nothing to
        // hit, so the step adds no generators and both maps are zero on all of the source.
        if target_cc_dim == 0 && target_res_dim == 0 {
            self.add_generators(b, 0);
            chain_map.extend_by_zero(t);
            differential.extend_by_zero(t);
            chain_map.set_kernel(t, None);
            chain_map.set_image(t, None);
            chain_map.set_quasi_inverse(
                t,
                Some(QuasiInverse::new(None, Matrix::new(p, 0, source_dim))),
            );
            differential.set_kernel(t, None);
            differential.set_image(t, None);
            differential.set_quasi_inverse(t, None);
            if b.s() > 0 {
                self.write_differential(b, 0, target_res_dim)?;
            }
            return Ok(());
        }

        let mut matrix = AugmentedMatrix::<3>::new_with_capacity(
            p,
            source_dim,
            &[target_cc_dim, target_res_dim, source_dim],
            source_dim + MAX_NEW_GENS,
            0,
        );
        {
            let _guard = ParallelGuard::new();
            chain_map.get_matrix(matrix.segment(0, 0), t);
            differential.get_matrix(matrix.segment(1, 1), t);
        }
        matrix.segment(2, 2).add_identity();
        matrix.row_reduce();

        let cc_new_gens = matrix.extend_to_surjection(0, target_cc_dim, 0);
        let mut num_new_gens = cc_new_gens.len();

        if b.s() > 0 {
            let desired_image = self.kernel(b - Bidegree::s_t(1, 0));
            num_new_gens += matrix
                .inner
                .extend_image(matrix.start[1], matrix.end[1], &desired_image, 0)
                .len();
        }

        self.add_generators(b, num_new_gens);
        let new_rows = source_dim..source_dim + num_new_gens;
        chain_map.add_generators_from_matrix_rows(
            t,
            matrix.segment(0, 0).row_slice(new_rows.start, new_rows.end),
        );
        differential.add_generators_from_matrix_rows(
            t,
            matrix.segment(1, 1).row_slice(new_rows.start, new_rows.end),
        );

        // Only the chain map's quasi-inverse is kept, for lifting maps of resolutions. Its kernel is
        // all of the source above the module's top degree, too large to store.
        chain_map.set_kernel(t, None);
        chain_map.set_image(t, None);
        chain_map.set_quasi_inverse(
            t,
            Some(chain_map_quasi_inverse(
                &matrix,
                source_dim,
                num_new_gens,
                &cc_new_gens,
            )),
        );
        differential.set_kernel(t, None);
        differential.set_image(t, None);
        differential.set_quasi_inverse(t, None);

        if b.s() > 0 {
            self.write_differential(b, num_new_gens)?;
        }
        Ok(())
    }

    /// The kernel of `(d, f): F_{s, t} → F_{s - 1, t} ⊕ C_{s, t}`.
    fn kernel(&self, b: Bidegree) -> Subspace {
        let t = b.t();
        let source = &self.modules[b.s()];
        // At the stem boundary, `b` itself may have been skipped. Its degree `t` generators map to
        // nonzero elements, so they are not in the kernel the step above has to hit.
        source.compute_basis(t);
        if b.s() == 0 {
            self.zero_module.extend_by_zero(t);
        } else {
            self.modules[b.s() - 1].compute_basis(t);
        }
        self.target.compute_through_bidegree(b);

        let mut matrix = AugmentedMatrix::<3>::new(
            self.prime(),
            source.dimension(t),
            [
                self.target.module(b.s()).dimension(t),
                self.differentials[b.s()].target().dimension(t),
                source.dimension(t),
            ],
        );
        {
            let _guard = ParallelGuard::new();
            self.chain_maps[b.s()].get_matrix(matrix.segment(0, 0), t);
            self.differentials[b.s()].get_matrix(matrix.segment(1, 1), t);
        }
        matrix.segment(2, 2).add_identity();
        matrix.row_reduce();
        matrix.compute_kernel()
    }

    /// The largest candidate subalgebra that applies at `b`, which is not ordinary.
    fn subalgebra_for(&self, b: Bidegree) -> &Subalgebra {
        let shifted = b - Bidegree::s_t(0, self.max_degree);
        self.subalgebras
            .iter()
            .filter(|subalgebra| subalgebra.is_applicable(shifted))
            .max_by_key(|subalgebra| subalgebra.dimension())
            .unwrap_or(&self.subalgebras[0])
    }

    fn step_resolution_with_result(&self, b: Bidegree) -> anyhow::Result<()> {
        let set_data = || {
            let d = &self.differentials[b.s()];
            let c = &self.chain_maps[b.s()];

            d.set_kernel(b.t(), None);
            d.set_image(b.t(), None);
            d.set_quasi_inverse(b.t(), None);

            c.set_kernel(b.t(), None);
            c.set_image(b.t(), None);
            c.set_quasi_inverse(b.t(), None);
        };
        self.modules[b.s()].compute_basis(b.t());
        if b.s() > 0 {
            self.modules[b.s() - 1].compute_basis(b.t());
        }
        self.target.compute_through_bidegree(b);

        // A save file holds only the differential, which determines the step above `s = 0`, where
        // the chain map is zero.
        if b.s() > 0
            && let Some(store) = self.save_dir.store()
            && let Some(step) = store.step(b, false)?
        {
            tracing::info!(%b, "Loading differential");

            // The saved vectors have the target dimension of the run that wrote them, which need
            // not be the current one: a save resolved further than this run reaches is longer,
            // one resolved less far is shorter.
            self.add_generators(b, step.differentials.len());
            self.differentials[b.s()].add_generators_from_rows(b.t(), step.differentials);
            self.chain_maps[b.s()].extend_by_zero(b.t());

            set_data();

            return Ok(());
        }

        if self.is_ordinary(b) {
            return self.step_ordinary(b);
        }

        self.step_resolution_with_subalgebra(b, self.subalgebra_for(b))?;
        self.chain_maps[b.s()].extend_by_zero(b.t());

        set_data();
        Ok(())
    }

    fn step_resolution(&self, b: Bidegree) {
        self.step_resolution_with_result(b)
            .unwrap_or_else(|e| panic!("Error computing bidegree {b}: {e}"));
    }

    /// This function resolves up till a fixed stem instead of a fixed t.
    #[tracing::instrument(skip(self), fields(self = self.name, %max))]
    pub fn compute_through_stem(&self, max: Bidegree) {
        let _lock = self.lock.lock();

        self.extend_through_degree(max.s());
        self.algebra().compute_basis(max.t());

        let min_degree = self.min_degree();
        let max_s = max.s();
        let max_n = max.n();

        let in_region = |s: i32, t: i32| -> bool {
            (0..=max_s).contains(&s) && t >= min_degree && t - s <= max_n
        };

        let is_ordinary = |s: i32, t: i32| self.is_ordinary(Bidegree::s_t(s, t));

        // `(s, t)` may be computed once its same-row predecessor `(s, t - 1)` and its diagonal
        // predecessor are committed. The diagonal predecessor of an ordinary step is `(s - 1, t)`,
        // whose kernel it hits, and otherwise `(s - 1, t - 1)` (the relaxed graph); `s == 0` has
        // none. `progress[s]` is the largest committed `t` in row `s`, so it doubles as a
        // "predecessor committed" test.
        let ready = |s: i32, t: i32, progress: &[i32]| -> bool {
            in_region(s, t)
                && progress[s as usize] >= t - 1
                && match s {
                    0 => true,
                    // At the stem edge `(s - 1, t)` lies outside the computed region, so we treat
                    // it as satisfied.
                    _ if is_ordinary(s, t) => {
                        t - (s - 1) > max_n || progress[(s - 1) as usize] >= t
                    }
                    _ => progress[(s - 1) as usize] >= t - 1,
                }
        };

        let tracing_span = tracing::Span::current();
        maybe_rayon::in_place_scope(|scope| {
            let _tracing_guard = tracing_span.enter();

            let mut progress: Vec<i32> = vec![min_degree - 1; max_s as usize + 1];

            let (sender, receiver) = mpsc::channel();

            let spawn_bidegree = |b: Bidegree, sender: mpsc::Sender<SenderData>| {
                if self.has_computed_bidegree(b) {
                    SenderData::send(b, sender);
                } else {
                    let tracing_span = tracing_span.clone();
                    scope.spawn(move |_| {
                        let _tracing_guard = tracing_span.enter();
                        if crate::utils::parallel::is_in_parallel() {
                            SenderData::send_retry(b, sender);
                            return;
                        }
                        self.step_resolution(b);
                        SenderData::send(b, sender);
                    });
                }
            };

            // Seed the base of every row that has no in-region predecessor. An ordinary
            // `(s, min_degree)` with `s > 0` has `(s - 1, min_degree)`, so it is spawned instead.
            for s in 0..=max_s {
                if s == 0 || !is_ordinary(s, min_degree) {
                    spawn_bidegree(Bidegree::s_t(s, min_degree), sender.clone());
                }
            }
            drop(sender);

            while let Ok(SenderData { b, retry, sender }) = receiver.recv() {
                if retry {
                    spawn_bidegree(b, sender);
                    continue;
                }
                assert!(progress[b.s() as usize] == b.t() - 1);
                progress[b.s() as usize] = b.t();

                // Completing `b` can only make ready the bidegrees it is a predecessor of: its
                // same-row successor `(s, t + 1)`, and `(s + 1, t)` if that is ordinary or
                // `(s + 1, t + 1)` if that is not. `ready` requires *both* predecessors, so of the
                // two completions that could spawn a given bidegree, only the later one does.
                let same_row = b + Bidegree::s_t(0, 1);
                let above = b + Bidegree::s_t(1, 0);
                let diagonal = b + Bidegree::s_t(1, 1);
                let successors = [
                    Some(same_row),
                    is_ordinary(above.s(), above.t()).then_some(above),
                    (!is_ordinary(diagonal.s(), diagonal.t())).then_some(diagonal),
                ];

                for cand in successors.into_iter().flatten() {
                    if ready(cand.s(), cand.t(), &progress) {
                        spawn_bidegree(cand, sender.clone());
                    }
                }
            }
        });
    }
}

impl<M: ZeroModule<Algebra = MilnorAlgebra>> ChainComplex for Resolution<M> {
    type Algebra = MilnorAlgebra;
    type Homomorphism = FreeModuleHomomorphism<FreeModule<Self::Algebra>>;
    type Module = FreeModule<Self::Algebra>;

    fn prime(&self) -> ValidPrime {
        self.zero_module.prime()
    }

    fn algebra(&self) -> Arc<Self::Algebra> {
        self.zero_module.algebra()
    }

    fn module(&self, s: i32) -> Arc<Self::Module> {
        Arc::clone(&self.modules[s])
    }

    fn zero_module(&self) -> Arc<Self::Module> {
        Arc::clone(&self.zero_module)
    }

    fn min_degree(&self) -> i32 {
        0
    }

    fn has_computed_bidegree(&self, b: Bidegree) -> bool {
        self.differentials.len() > b.s() && self.differential(b.s()).next_degree() > b.t()
    }

    fn differential(&self, s: i32) -> Arc<Self::Homomorphism> {
        Arc::clone(&self.differentials[s])
    }

    #[tracing::instrument(skip(self), fields(self = self.name, %max))]
    fn compute_through_bidegree(&self, max: Bidegree) {
        let _lock = self.lock.lock();

        self.extend_through_degree(max.s());
        self.algebra().compute_basis(max.t());

        for t in 0..=max.t() {
            for s in 0..=max.s() {
                let b = Bidegree::s_t(s, t);
                if self.has_computed_bidegree(b) {
                    continue;
                }
                self.step_resolution(b);
            }
        }
    }

    fn next_homological_degree(&self) -> i32 {
        self.modules.len()
    }

    fn save_dir(&self) -> &SaveDirectory {
        &self.save_dir
    }

    fn apply_quasi_inverse<T, S>(&self, results: &mut [T], b: Bidegree, inputs: &[S]) -> bool
    where
        for<'a> &'a mut T: Into<FpSliceMut<'a>>,
        for<'a> &'a S: Into<FpSlice<'a>>,
    {
        self.apply_quasi_inverse_fallible(results, b, inputs)
            .unwrap_or_else(|e| panic!("apply_quasi_inverse failed at {b}: {e:#}"));
        true
    }
}

impl<M: ZeroModule<Algebra = MilnorAlgebra>> Resolution<M> {
    /// The fallible core of [`ChainComplex::apply_quasi_inverse`].
    ///
    /// Reads the quasi-inverse at `b` from the save store when the store holds it, and otherwise
    /// regenerates it with a [`RecomputeReader`], so a quasi-inverse is always available. The errors
    /// are those of the save store and `FpVector::update_from_bytes`.
    fn apply_quasi_inverse_fallible<T, S>(
        &self,
        results: &mut [T],
        b: Bidegree,
        inputs: &[S],
    ) -> anyhow::Result<()>
    where
        for<'a> &'a mut T: Into<FpSliceMut<'a>>,
        for<'a> &'a S: Into<FpSlice<'a>>,
    {
        let p = self.prime();
        let source = &self.modules[b.s()];
        let target = &self.modules[b.s() - 1];
        let algebra = target.algebra();

        // `RecomputeReader` yields the same kind of command stream as the store, so the loop below
        // is unchanged either way.
        let saved = match self.save_dir.store() {
            Some(store) if !*RECOMPUTE_QI => store.nassau_qi_reader(b)?,
            _ => None,
        };
        type Commands<'r> = Box<dyn Iterator<Item = anyhow::Result<NassauCommand>> + 'r>;
        let saved_subalgebra;
        let (target_dim, zero_mask_dim, subalgebra, commands): (_, _, &Subalgebra, Commands<'_>) =
            match saved {
                Some(reader) => {
                    saved_subalgebra =
                        Subalgebra::from_store_profile(&algebra, reader.subalgebra_profile())?;
                    (
                        reader.target_dim() as usize,
                        reader.zero_mask_dim() as usize,
                        &saved_subalgebra,
                        Box::new(reader),
                    )
                }
                None => {
                    let reader = RecomputeReader::new(self, b);
                    (
                        reader.target_dim,
                        reader.zero_mask_dim,
                        reader.subalgebra,
                        Box::new(reader),
                    )
                }
            };

        let mut inputs: Vec<FpVector> = inputs.iter().map(|x| x.into().to_owned()).collect();
        let mut mask: Vec<usize> = Vec::with_capacity(zero_mask_dim + 8);
        mask.extend(subalgebra.signature_mask(&algebra, source, b.t(), &zero_signature(), None));

        let mut scratch0 = FpVector::new(p, zero_mask_dim);
        let mut scratch1 = FpVector::new(p, target_dim);

        // If the quasi-inverse was computed using incomplete information, we need to figure
        // out what the differentials in this bidegree hit and use them to lift. these
        // variables are trivial if there is no such problem.
        //
        // target_zero_mask is the signature mask of the target under the zero signature.
        //
        // dx_matrix is an AugmentedMatrix::<3>.
        //
        // Each row of this matrix is of the form [r; dx; x], where x is an element of the
        // source of signature zero, expressed in the masked basis, and dx is the value of
        // the differential on x. Then r is the entries of dx that have zero signature,
        // which we include so that the rref of the matix is nice. In practice, we keep r
        // empty until the very end, and then populate it manually.
        //
        // At the beginning the x's will be the new generators in this bidegree. As we read
        // in the quasi-inverses for the zero signature, we keep on reducing this so that dx
        // is zero in the pivot columns of the quasi-inverse. We can then use (the rref of)
        // this matrix to lift remaining elements with zero signature.
        let (mut target_zero_mask, mut dx_matrix) = if zero_mask_dim != mask.len() {
            let num_new_gens = source.number_of_gens_in_degree(b.t());
            assert_eq!(mask.len(), zero_mask_dim + num_new_gens);

            let target_zero_mask: Vec<usize> = subalgebra
                .signature_mask(&algebra, target, b.t(), &zero_signature(), None)
                .collect();
            let mut matrix = AugmentedMatrix::<3>::new(
                p,
                num_new_gens,
                [target_zero_mask.len(), target.dimension(b.t()), mask.len()],
            );

            for i in 0..num_new_gens {
                let dx = self.differentials[b.s()].output(b.t(), i);
                matrix
                    .row_segment_mut(i, 1, 1)
                    .slice_mut(0, dx.len())
                    .add(dx.as_slice(), 1);
                matrix
                    .row_segment_mut(i, 2, 2)
                    .add_basis_element(zero_mask_dim + i, 1);
            }

            (target_zero_mask, matrix)
        } else {
            (Vec::new(), AugmentedMatrix::<3>::new(p, 0, [0, 0, 0]))
        };

        for cmd in commands {
            match cmd? {
                NassauCommand::Signature(words) => {
                    let signature = subalgebra.signature_from_store(&words)?;
                    mask.clear();
                    mask.extend(subalgebra.signature_mask(
                        &algebra,
                        source,
                        b.t(),
                        &signature,
                        None,
                    ));
                    scratch0.set_scratch_vector_size(mask.len());
                }
                NassauCommand::Fix => {
                    // We need to fix the differential problem
                    //
                    // First manually add_masked the second segment to the first, which we use
                    // for row reduction. We do this manually for borrow checker reasons.
                    for (j, &k) in target_zero_mask.iter().enumerate() {
                        for i in 0..dx_matrix.rows() {
                            let c = dx_matrix.row_segment(i, 1, 1).entry(k);
                            if c != 0 {
                                dx_matrix.row_segment_mut(i, 0, 0).add_basis_element(j, c);
                            }
                        }
                    }
                    dx_matrix.row_reduce();

                    // Now reduce by these elements
                    for i in 0..dx_matrix.rows() {
                        let masked_col = dx_matrix.row(i).first_nonzero().unwrap().0;
                        assert_eq!(dx_matrix.pivots()[masked_col], i as isize);
                        let col = target_zero_mask[masked_col];

                        for (input, output) in inputs.iter_mut().zip(results.iter_mut()) {
                            let entry = input.entry(col);
                            if entry != 0 {
                                output.into().add_unmasked(
                                    dx_matrix.row_segment(i, 2, 2),
                                    entry,
                                    &mask,
                                );
                                input
                                    .as_slice_mut()
                                    .add(dx_matrix.row_segment(i, 1, 1), p - entry);
                            }
                        }
                    }

                    // Drop these objects to save a bit of memory
                    target_zero_mask.clear();
                    target_zero_mask.shrink_to_fit();
                    dx_matrix = AugmentedMatrix::<3>::new(p, 0, [0, 0, 0]);
                }
                NassauCommand::Pivot {
                    col,
                    lift_bytes,
                    image_bytes,
                } => {
                    let col = col as usize;
                    scratch0.update_from_bytes(&mut &lift_bytes[..])?;
                    scratch1.update_from_bytes(&mut &image_bytes[..])?;
                    for (input, output) in inputs.iter_mut().zip(results.iter_mut()) {
                        let entry = input.entry(col);
                        if entry != 0 {
                            output
                                .into()
                                .add_unmasked(scratch0.as_slice(), entry, &mask);
                            // If we resume a resolve_through_stem, input may be longer than
                            // scratch1.
                            input
                                .slice_mut(0, scratch1.len())
                                .add(scratch1.as_slice(), p - entry);
                        }
                    }

                    // Row reduce the differentials
                    if !target_zero_mask.is_empty() {
                        for i in 0..dx_matrix.rows() {
                            let entry = dx_matrix.row_segment(i, 1, 1).entry(col);
                            if entry != 0 {
                                dx_matrix
                                    .row_segment_mut(i, 2, 2)
                                    .slice_mut(0, zero_mask_dim)
                                    .add(scratch0.as_slice(), p - entry);
                                dx_matrix
                                    .row_segment_mut(i, 1, 1)
                                    .slice_mut(0, target_dim)
                                    .add(scratch1.as_slice(), p - entry);
                            }
                        }
                    }
                }
            }
        }

        for dx in inputs {
            assert!(
                dx.is_zero(),
                "remainder non-zero at {b}\nAlgebra: {subalgebra}\ndx: {}",
                target.element_to_string(b.t(), dx.as_slice())
            );
        }
        Ok(())
    }
}

/// A streaming iterator that regenerates the quasi-inverse of `d_{b.s}` at bidegree `b` on the
/// fly, as the [`NassauCommand`]s that [`Resolution::write_qi`] writes to the store.
///
/// This lets [`ChainComplex::apply_quasi_inverse`] consume a recomputed quasi-inverse through the
/// same code path as a saved one; only the source of commands differs. The quasi-inverse is
/// re-derived from `differentials[b.s]` alone (plus the module bases and the subalgebra that the
/// step at `(s + 1, t)` used), never the rest of the resolution.
///
/// It advances one signature at a time, holding only that signature's matrices plus the commands
/// they serialize to, so its peak memory is on the order of what resolving this bidegree
/// originally required, never the whole quasi-inverse.
///
/// A lift is only requested once `differentials[b.s]` is complete at `b.t()`, so the recomputed
/// quasi-inverse is computed on the full target and never emits a [`NassauCommand::Fix`].
struct RecomputeReader<'a, M: ZeroModule<Algebra = MilnorAlgebra>> {
    res: &'a Resolution<M>,
    b: Bidegree,
    subalgebra: &'a Subalgebra,
    algebra: Arc<MilnorAlgebra>,
    /// Target dimension of the qi (dimension of `F_{s-1}` at `t`).
    target_dim: usize,
    /// Dimension of the zero-signature masked source.
    zero_mask_dim: usize,
    signatures: std::vec::IntoIter<MilnorBasisElement>,
    scratch: FpVector,
    pending: VecDeque<NassauCommand>,
}

impl<'a, M: ZeroModule<Algebra = MilnorAlgebra>> RecomputeReader<'a, M> {
    /// Set up the regeneration of the quasi-inverse of `d_{b.s}` at `b`, emitting nothing yet.
    fn new(res: &'a Resolution<M>, b: Bidegree) -> Self {
        #[cfg(test)]
        {
            *res.qi_recomputes.entry(b).or_default() += 1;
        }
        let (s, t) = (b.s(), b.t());
        // The qi at `b` is the one the step at `(s + 1, t)` writes, so use that step's subalgebra.
        let subalgebra = res.subalgebra_for(b + Bidegree::s_t(1, 0));
        // `src` is the source of `d_s` (= F_s), `tgt` its target (= F_{s-1}).
        let src = &res.modules[s];
        let tgt = &res.modules[s - 1];
        src.compute_basis(t);
        tgt.compute_basis(t);
        let algebra = tgt.algebra();

        let target_dim = tgt.dimension(t);
        let zero_mask_dim = subalgebra
            .signature_mask(&algebra, src, t, &zero_signature(), None)
            .count();

        // Zero signature first, then the rest, matching the write order.
        let signatures: Vec<MilnorBasisElement> = std::iter::once(zero_signature())
            .chain(subalgebra.signatures(t))
            .collect();

        Self {
            res,
            b,
            subalgebra,
            algebra,
            target_dim,
            zero_mask_dim,
            signatures: signatures.into_iter(),
            scratch: FpVector::new(res.prime(), 0),
            pending: VecDeque::new(),
        }
    }

    /// Row-reduce `d_s` restricted to `signature` and queue the resulting commands, as `write_qi`
    /// does during resolution. Queues nothing if the block has no pivots.
    fn write_signature(&mut self, signature: &MilnorBasisElement) -> anyhow::Result<()> {
        let (s, t) = (self.b.s(), self.b.t());
        let p = self.res.prime();

        let src_mask: Vec<usize> = self
            .subalgebra
            .signature_mask(&self.algebra, &self.res.modules[s], t, signature, None)
            .collect();
        let tgt_mask: Vec<usize> = self
            .subalgebra
            .signature_mask(&self.algebra, &self.res.modules[s - 1], t, signature, None)
            .collect();

        let full_matrix = {
            let _guard = ParallelGuard::new();
            self.res.differentials[s].get_partial_matrix(t, &src_mask)
        };
        let mut masked_matrix =
            AugmentedMatrix::new(p, src_mask.len(), [tgt_mask.len(), src_mask.len()]);
        masked_matrix
            .segment(0, 0)
            .add_masked(&full_matrix, &tgt_mask);
        masked_matrix.segment(1, 1).add_identity();
        masked_matrix.row_reduce();

        Resolution::<M>::write_qi(
            &mut Some(&mut self.pending),
            &mut self.scratch,
            self.subalgebra,
            signature,
            &tgt_mask,
            &full_matrix,
            &masked_matrix,
        )
    }
}

impl<M: ZeroModule<Algebra = MilnorAlgebra>> Iterator for RecomputeReader<'_, M> {
    type Item = anyhow::Result<NassauCommand>;

    /// Hand out the next command of the quasi-inverse, regenerating the next signature's block
    /// whenever the queue runs dry. Returns `None` once every signature has been processed.
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(cmd) = self.pending.pop_front() {
                return Some(Ok(cmd));
            }
            let signature = self.signatures.next()?;
            if let Err(e) = self.write_signature(&signature) {
                return Some(Err(e));
            }
        }
    }
}

impl<M: ZeroModule<Algebra = MilnorAlgebra>> AugmentedChainComplex for Resolution<M> {
    type ChainMap = FreeModuleHomomorphism<M>;
    type TargetComplex = FiniteChainComplex<M, FullModuleHomomorphism<M, M>>;

    fn target(&self) -> Arc<Self::TargetComplex> {
        Arc::clone(&self.target)
    }

    fn chain_map(&self, s: i32) -> Arc<Self::ChainMap> {
        Arc::clone(&self.chain_maps[s])
    }
}

/// The quasi-inverse of the chain map `f` of an ordinary step, read off the step's matrix.
///
/// `matrix` is `[f | d | I]` in reduced row echelon form, with the rows that
/// `extend_to_surjection` added for the columns `cc_new_gens` of `f` appended. Those rows are the
/// first of the `num_new_gens` new generators, each mapping to its column. The other columns of `f`
/// are pivots, and a pivot row is its column plus entries in the new generators' columns only, so
/// the preimage of a pivot column is its row's `I` part minus those new generators.
fn chain_map_quasi_inverse(
    matrix: &AugmentedMatrix<3>,
    source_dim: usize,
    num_new_gens: usize,
    cc_new_gens: &[usize],
) -> QuasiInverse {
    let p = matrix.prime();
    let target_dim = matrix.end[0] - matrix.start[0];
    let mut preimage = Matrix::new(p, target_dim, source_dim + num_new_gens);
    for (k, &column) in cc_new_gens.iter().enumerate() {
        preimage.row_mut(column).set_entry(source_dim + k, 1);
    }
    for column in 0..target_dim {
        let Ok(row) = usize::try_from(matrix.pivots()[matrix.start[0] + column]) else {
            continue;
        };
        let mut out = preimage.row_mut(column);
        out.slice_mut(0, source_dim)
            .assign(matrix.row_segment(row, 2, 2));
        let image = matrix.row_segment(row, 0, 0);
        for (k, &new_column) in cc_new_gens.iter().enumerate() {
            let c = image.entry(new_column);
            if c != 0 {
                out.add_basis_element(source_dim + k, p - c);
            }
        }
    }
    QuasiInverse::new(None, preimage)
}

#[cfg(test)]
mod tests {
    use algebra::module::FDModule;
    use expect_test::expect;
    use fp::prime::Prime;

    use super::*;

    #[test]
    fn test_restart_stem() {
        let res = crate::utils::construct_nassau("S_2", None).unwrap();
        res.compute_through_stem(Bidegree::n_s(14, 8));
        res.compute_through_bidegree(Bidegree::s_t(5, 19));

        expect![[r#"
            ·                             
            ·                     ·       
            ·                   · ·     · 
            ·                 ·   ·     · 
            ·             ·   ·         · · 
            ·     ·       · · ·         · ·   
            ·   · ·     · · ·           · · ·   
            · ·   ·       ·               ·       
            ·                                       
        "#]]
        .assert_eq(&res.graded_dimension_string());
    }

    /// Cross-check the secondary (d2) computation on a *save-backed* Nassau resolution computed
    /// with the relaxed [`Resolution::compute_through_stem`] against the standard resolution. This
    /// exercises the quasi-inverse save files, which under the relaxed schedule are always written
    /// using the "incomplete information" (`NassauCommand::Fix`) path, since a bidegree is computed
    /// while ignoring the same-degree generators of its target.
    #[test]
    fn test_stem_concurrent_secondary() {
        use std::sync::Arc;

        use algebra::pair_algebra::PairAlgebra;

        use crate::{
            chain_complex::FreeChainComplex, resolution::secondary::SecondaryResolution,
            secondary::SecondaryLift, utils::construct_standard,
        };

        /// Render every non-trivial d2 in `lift` as one line, for comparison across resolutions.
        fn d2_chart<CC>(lift: &SecondaryResolution<CC>) -> String
        where
            CC: FreeChainComplex,
            CC::Algebra: PairAlgebra,
        {
            let underlying = lift.underlying();
            let mut out = String::new();
            // Mirror the guarded iteration in `SecondaryResolution::e3_page`.
            for b in underlying.iter_stem() {
                if b.t() > 0 && underlying.has_computed_bidegree(b + Bidegree::n_s(-1, 2)) {
                    let matrix = lift.homotopy(b.s() + 2).homotopies.hom_k(b.t());
                    if matrix.iter().any(|row| !row.is_empty()) {
                        out.push_str(&format!("d2 {b}: {matrix:?}\n"));
                    }
                }
            }
            out
        }

        let max = Bidegree::n_s(20, 7);

        let dir = tempfile::TempDir::new().unwrap();
        let nassau = crate::utils::construct_nassau("S_2", Some(dir.path().to_owned())).unwrap();
        nassau.compute_through_stem(max);
        let nassau_lift = SecondaryResolution::new(Arc::new(nassau));
        nassau_lift.extend_all();

        let standard = construct_standard::<false, _, _>("S_2", None).unwrap();
        standard.compute_through_stem(max);
        let standard_lift = SecondaryResolution::new(Arc::new(standard));
        standard_lift.extend_all();

        let nassau_chart = d2_chart(&nassau_lift);
        // Both charts are built by the same guarded iteration, so an empty pair would compare
        // equal without having compared any d2 at all.
        assert!(
            !nassau_chart.is_empty(),
            "no d2 differentials were compared"
        );

        assert_eq!(
            nassau_chart,
            d2_chart(&standard_lift),
            "secondary d2 chart differs between Nassau (save-backed, relaxed schedule) and \
             standard"
        );
    }

    /// The trivial module over `algebra`.
    fn sphere(algebra: MilnorAlgebra) -> Arc<FDModule<MilnorAlgebra>> {
        Arc::new(FDModule::new(
            Arc::new(algebra),
            "k".to_string(),
            bivec::BiVec::from_vec(0, vec![1]),
        ))
    }

    /// $A^{\mathbb{C}}/\tau$.
    #[cfg(feature = "odd-primes")]
    fn c_tau() -> MilnorAlgebra {
        MilnorAlgebra::motivic_mod_tau(MilnorProfile::default(), false)
    }

    /// Check that `d_{s - 1} d_s` vanishes on every generator of `res`.
    fn assert_d_squared_zero(res: &Resolution<FDModule<MilnorAlgebra>>) {
        let p = res.prime();
        for b in res.iter_stem().filter(|b| b.s() >= 2) {
            let d = res.differential(b.s());
            let dd = res.differential(b.s() - 1);
            let mut dx = FpVector::new(p, d.target().dimension(b.t()));
            let mut ddx = FpVector::new(p, dd.target().dimension(b.t()));
            for i in 0..res.number_of_gens_in_bidegree(b) {
                let x = res
                    .module(b.s())
                    .operation_generator_to_index(0, 0, b.t(), i);
                dx.set_to_zero();
                ddx.set_to_zero();
                d.apply_to_basis_element(dx.as_slice_mut(), 1, b.t(), x);
                dd.apply(ddx.as_slice_mut(), 1, b.t(), dx.as_slice());
                assert!(ddx.is_zero(), "d^2 != 0 on generator {i} at {b}");
            }
        }
    }

    /// Check that the augmentation's quasi-inverse lifts every basis element of the module.
    fn assert_augmentation_lifts(res: &Resolution<FDModule<MilnorAlgebra>>) {
        let p = res.prime();
        let augmentation = res.chain_map(0);
        let module = res.target().module(0);
        for t in res.min_degree()..res.module(0).max_computed_degree() + 1 {
            let qi = augmentation.quasi_inverse(t).unwrap();
            let source_dim = res.module(0).dimension(t);
            for j in 0..module.dimension(t) {
                let mut e = FpVector::new(p, module.dimension(t));
                e.set_entry(j, 1);
                let mut lift = FpVector::new(p, source_dim);
                qi.apply(lift.as_slice_mut(), 1, e.as_slice());
                let mut image = FpVector::new(p, module.dimension(t));
                augmentation.apply(image.as_slice_mut(), 1, t, lift.as_slice());
                assert_eq!(image, e, "augmentation lift fails at t = {t}");
            }
        }
    }

    /// Resolve `module` through `max` with this and the standard algorithm, and check that the
    /// ranks agree everywhere, that `d^2 = 0`, and that a nontrivial subalgebra was used somewhere.
    fn assert_matches_standard(
        module: Arc<FDModule<MilnorAlgebra>>,
        save_dir: Option<std::path::PathBuf>,
        max: Bidegree,
    ) -> Resolution<FDModule<MilnorAlgebra>> {
        let complex: FiniteChainComplex<_> = FiniteChainComplex::ccdz(Arc::clone(&module));
        let standard = crate::resolution::Resolution::new(Arc::new(complex));
        standard.compute_through_stem(max);

        let nassau = Resolution::new_with_save(module, save_dir).unwrap();
        nassau.compute_through_stem(max);

        for b in standard.iter_stem() {
            assert_eq!(
                nassau.number_of_gens_in_bidegree(b),
                standard.number_of_gens_in_bidegree(b),
                "rank mismatch at {b}"
            );
        }
        assert_d_squared_zero(&nassau);
        assert_augmentation_lifts(&nassau);
        assert!(
            nassau
                .iter_stem()
                .any(|b| !nassau.is_ordinary(b) && nassau.subalgebra_for(b).dimension() > 1),
            "no subalgebra was used"
        );
        nassau
    }

    /// The sphere at `p = 2`, through the concurrent scheduler.
    #[test]
    fn test_classical() {
        assert_matches_standard(
            sphere(MilnorAlgebra::new(fp::prime::TWO, false)),
            None,
            Bidegree::n_s(20, 10),
        );
    }

    /// Cη, Cν, and Cη ∨ S² in a basis where `Sq2 x0` hits a sum. The top cell of Cν is high enough
    /// that ignoring it picks subalgebras below their vanishing line. In the last, the
    /// augmentation's quasi-inverse needs a new generator to correct a lift.
    #[test]
    fn test_finite_modules() {
        let fd = |gens: serde_json::Value, action: &str| {
            serde_json::json!({
                "type": "finite dimensional module",
                "p": 2,
                "gens": gens,
                "actions": [action],
            })
        };
        let specs = [
            fd(serde_json::json!({ "x0": 0, "x2": 2 }), "Sq2 x0 = x2"),
            fd(serde_json::json!({ "x0": 0, "x4": 4 }), "Sq4 x0 = x4"),
            fd(
                serde_json::json!({ "x0": 0, "a": 2, "b": 2 }),
                "Sq2 x0 = a + b",
            ),
        ];
        for spec in specs {
            let algebra = Arc::new(MilnorAlgebra::new(fp::prime::TWO, false));
            let module = Arc::new(FDModule::from_json(algebra, &spec).unwrap());
            assert_matches_standard(module, None, Bidegree::n_s(18, 10));
        }
    }

    #[test]
    fn test_tmf() {
        let a2 = MilnorAlgebra::new_with_profile(
            fp::prime::TWO,
            MilnorProfile {
                truncated: true,
                q_part: !0,
                p_part: vec![3, 2, 1],
            },
            false,
        );
        let res = assert_matches_standard(sphere(a2), None, Bidegree::n_s(30, 14));
        let gens = |n, s| res.number_of_gens_in_bidegree(Bidegree::n_s(n, s));
        assert_eq!(gens(3, 1), 1, "h_2");
        assert_eq!(gens(7, 1), 0, "no h_3 over A(2)");
    }

    /// $C\tau$, which is the sphere over $A^{\mathbb{C}}/\tau$.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn test_c_tau() {
        assert_matches_standard(sphere(c_tau()), None, Bidegree::n_s(20, 12));
    }

    /// The sphere at odd primes, far enough out that `b_{1, 0}` sets the slope of $A(1)$ at 5.
    #[cfg(feature = "odd-primes")]
    #[test]
    fn test_odd_primes() {
        for (p, n) in [(3, 60), (5, 120)] {
            let algebra = MilnorAlgebra::new(ValidPrime::new(p), false);
            assert_matches_standard(sphere(algebra), None, Bidegree::n_s(n, 6));
        }
    }

    /// The saved quasi-inverses lift boundaries, and a second resolution loads the saved
    /// differentials, at every shape.
    ///
    /// The boundaries lifted are `c d(e)` for every basis element `e` and a coefficient `c` that is
    /// not 1 at odd primes. Those of the new generators are lifted through the `NassauCommand::Fix`
    /// path, and the rest through the records of their signatures.
    #[test]
    fn test_save_files() {
        #[cfg_attr(not(feature = "odd-primes"), expect(unused_mut))]
        let mut targets = vec![(
            sphere(MilnorAlgebra::new(fp::prime::TWO, false)),
            Bidegree::n_s(16, 8),
        )];
        #[cfg(feature = "odd-primes")]
        targets.extend([
            (sphere(c_tau()), Bidegree::n_s(16, 8)),
            (
                sphere(MilnorAlgebra::new(ValidPrime::new(3), false)),
                Bidegree::n_s(40, 5),
            ),
        ]);

        for (module, max) in targets {
            let dir = tempfile::TempDir::new().unwrap();
            let res =
                assert_matches_standard(Arc::clone(&module), Some(dir.path().to_owned()), max);
            let p = res.prime();
            let c = p.as_u32() - 1;
            let algebra = res.algebra();

            let mut lifted_nonzero_signature = 0;
            for b in res.iter_stem() {
                let next = b + Bidegree::s_t(1, 0);
                if b.s() == 0 || !res.has_computed_bidegree(next) || res.is_ordinary(next) {
                    continue;
                }
                let d = res.differential(b.s());
                let source = res.module(b.s());
                let source_dim = source.dimension(b.t());
                let target_dim = res.module(b.s() - 1).dimension(b.t());
                let inputs: Vec<FpVector> = (0..source_dim)
                    .map(|i| {
                        let mut e = FpVector::new(p, source_dim);
                        e.set_entry(i, 1);
                        let mut v = FpVector::new(p, target_dim);
                        d.apply(v.as_slice_mut(), c, b.t(), e.as_slice());
                        v
                    })
                    .collect();
                let mut results = vec![FpVector::new(p, source_dim); inputs.len()];
                assert!(res.apply_quasi_inverse(&mut results, b, &inputs));
                for (input, result) in inputs.iter().zip(&results) {
                    let mut image = FpVector::new(p, target_dim);
                    d.apply(image.as_slice_mut(), 1, b.t(), result.as_slice());
                    assert_eq!(&image, input, "lift fails at {b}");
                }

                // The quasi-inverse at `b` is written by the step at `next`, over its subalgebra.
                let zero_signature_dim = res
                    .subalgebra_for(next)
                    .signature_mask(&algebra, &source, b.t(), &zero_signature(), None)
                    .count();
                lifted_nonzero_signature += source_dim - zero_signature_dim;
            }
            assert!(
                lifted_nonzero_signature > 0,
                "no boundary of nonzero signature was lifted"
            );

            let loaded = Resolution::new_with_save(module, Some(dir.path().to_owned())).unwrap();
            loaded.compute_through_stem(max);
            for b in res.iter_stem() {
                let num_gens = res.number_of_gens_in_bidegree(b);
                assert_eq!(
                    loaded.number_of_gens_in_bidegree(b),
                    num_gens,
                    "loaded rank mismatch at {b}"
                );
                if b.s() == 0 {
                    continue;
                }
                // An output only spans the target generators that existed when it was computed or
                // saved.
                let target_dim = res.module(b.s() - 1).dimension(b.t());
                let padded = |res: &Resolution<_>, i| {
                    let d = res.differential(b.s());
                    let output = d.output(b.t(), i);
                    let mut v = FpVector::new(p, target_dim);
                    v.slice_mut(0, output.len()).add(output.as_slice(), 1);
                    v
                };
                for i in 0..num_gens {
                    assert_eq!(
                        padded(&loaded, i),
                        padded(&res, i),
                        "loaded d mismatch at {b}"
                    );
                }
            }
        }
    }

    /// The signatures of a subalgebra are its basis elements, by degree.
    #[test]
    fn test_signatures() {
        let ambient = MilnorAlgebra::new(fp::prime::TWO, false);
        let profile = MilnorProfile {
            truncated: true,
            q_part: 0,
            p_part: vec![2, 1],
        };
        let subalgebra = Subalgebra::new(&ambient, profile).unwrap();
        let signatures: Vec<_> = subalgebra.signatures(6).collect();
        let mut p_parts: Vec<Vec<PPartEntry>> = signatures
            .iter()
            .map(|s| s.p_part.iter().collect())
            .collect();
        p_parts.sort();
        assert_eq!(
            p_parts,
            [
                vec![0, 1],
                vec![1],
                vec![1, 1],
                vec![2],
                vec![2, 1],
                vec![3],
                vec![3, 1]
            ]
        );
        assert!(signatures.is_sorted_by_key(|s| s.degree));
        assert_eq!(subalgebra.signatures(3).count(), 4);
        assert_eq!(subalgebra.signatures(0).count(), 0);
    }

    /// The candidates grow, lie in the ambient, and start with the trivial subalgebra.
    #[test]
    fn test_candidates() {
        let ambient = MilnorAlgebra::new(fp::prime::TWO, false);
        let candidates = Subalgebra::candidates(&ambient);
        assert_eq!(candidates[0].to_string(), "F_2");
        assert!(
            candidates
                .windows(2)
                .all(|w| w[0].dimension() < w[1].dimension())
        );

        let a2 = MilnorAlgebra::new_with_profile(
            fp::prime::TWO,
            MilnorProfile {
                truncated: true,
                q_part: !0,
                p_part: vec![3, 2, 1],
            },
            false,
        );
        let capped = Subalgebra::candidates(&a2);
        assert_eq!(capped.last().unwrap().to_string(), "A(2)");
        assert!(capped.iter().all(|b| b.algebra.is_subalgebra_of(&a2)));
    }
}
