//! Cotor over the dual of an algebra, as the cohomology of $\Hom_A(P_\bullet, M)$ for a comodule.

use std::sync::Arc;

use algebra::{
    Bialgebra,
    comodule::{Comodule, FiniteComodule},
    module::{FDModule, Module, homomorphism::FreeModuleHomomorphism},
};
use dashmap::DashMap;
use fp::{matrix::Matrix, vector::FpVector};
use maybe_rayon::prelude::*;
use sseq::coordinates::Bidegree;

use super::{CochainCup, ExtAlgebra, ExtDifferential, ExtModule, tensor_resolution::Antipode};
use crate::chain_complex::FreeChainComplex;

/// The coboundary of $\Hom_A(P_\bullet, M)$ for a free resolution $P_\bullet$ of the ground field
/// and a [`Comodule`] $M$, whose cohomology is $\mathrm{Cotor}(M, k) = \Ext_A(k, M)$.
///
/// A comodule is presented as a module whose operations lower degree, so a cochain of filtration
/// `s` and internal degree `t` assigns to each generator $x$ of $P_s$ an element of $M_{t - |x|}$:
/// its basis is the pairs $(x, m_\alpha)$ with $|m_\alpha| = t - |x|$, in the order of the
/// generators and then of $M$'s basis. The coboundary is $(\delta f)(z) = f(dz) = \sum_x a_{zx}
/// f(x)$ for $dz = \sum_x a_{zx} x$, so it acts on $M$ by the coefficients of the resolution and
/// needs no antipode. Precomposition with any other map of $P_\bullet$ has the same form, which
/// makes this a [`CochainCup`] as well, and gives the products and Massey products of
/// [`ExtModule`].
pub struct CotorDifferential<CC, M>
where
    CC: FreeChainComplex,
    M: Comodule<Algebra = CC::Algebra>,
{
    /// $P_\bullet$: a free resolution of the ground field.
    resolution: Arc<CC>,
    /// The comodule $M$.
    comodule: Arc<M>,
    /// `(s, t)` → the cochain basis at `(s, t)`, as `(generator degree, generator index, M-basis
    /// index)`.
    cochain_bases: DashMap<(i32, i32), Arc<Vec<(i32, usize, usize)>>>,
    /// The coboundary out of each bidegree, kept because products and Massey products read it
    /// again.
    matrix_cache: DashMap<Bidegree, Arc<Matrix>>,
}

impl<CC, M> CotorDifferential<CC, M>
where
    CC: FreeChainComplex,
    M: Comodule<Algebra = CC::Algebra>,
{
    /// The coboundary of $\Hom_A(P_\bullet, M)$ for `resolution` = $P_\bullet$ and `comodule` =
    /// $M$.
    pub fn new(resolution: Arc<CC>, comodule: Arc<M>) -> Self {
        assert_eq!(resolution.prime(), comodule.prime());
        Self {
            resolution,
            comodule,
            cochain_bases: DashMap::new(),
            matrix_cache: DashMap::new(),
        }
    }

    /// The comodule $M$.
    pub fn comodule(&self) -> &Arc<M> {
        &self.comodule
    }

    /// Whether the cochains at `(s, t)` are known: $P_s$ is resolved through every degree whose
    /// generators pair with $M$ at internal degree `t`, and $M$ is known through `t - min P`.
    fn computed(&self, s: i32, t: i32) -> bool {
        let top = t - self.comodule.min_degree();
        if s < 0 || !self.resolution.has_computed_bidegree(Bidegree::s_t(s, top)) {
            return false;
        }
        let needed = t - self.resolution.min_degree();
        self.comodule.compute_basis(needed);
        self.comodule.max_degree().is_some() || self.comodule.max_computed_degree() >= needed
    }

    /// $\dim M_d$, zero outside the degrees of $M$.
    fn comodule_dimension(&self, d: i32) -> usize {
        if d < self.comodule.min_degree() || self.comodule.max_degree().is_some_and(|m| d > m) {
            0
        } else {
            self.comodule.dimension(d)
        }
    }

    /// The cochain basis at `(s, t)`; see [`CotorDifferential`].
    fn cochain_basis(&self, s: i32, t: i32) -> Arc<Vec<(i32, usize, usize)>> {
        if let Some(b) = self.cochain_bases.get(&(s, t)) {
            return Arc::clone(&b);
        }
        let mut basis = Vec::new();
        for t_x in self.resolution.min_degree()..=t - self.comodule.min_degree() {
            let dim = self.comodule_dimension(t - t_x);
            for x in 0..self
                .resolution
                .number_of_gens_in_bidegree(Bidegree::s_t(s, t_x))
            {
                for alpha in 0..dim {
                    basis.push((t_x, x, alpha));
                }
            }
        }
        Arc::clone(
            self.cochain_bases
                .entry((s, t))
                .or_insert_with(|| Arc::new(basis))
                .value(),
        )
    }

    /// The matrix of $f \mapsto f \circ g$ from the cochains at `(src_s, src_t)` to those at
    /// `(tgt_s, tgt_t)`, for a map $g\colon P_{\mathrm{tgt\_s}} \to P_{\mathrm{src\_s}}$ lowering
    /// internal degree by `tgt_t - src_t`, of which `get_image(t_z, z)` is the value on the
    /// generator $z$ of degree `t_z`.
    ///
    /// With $g(z) = \sum_x a_{zx} x$, the entry at $((x, m), (z, m'))$ is the coefficient of $m'$
    /// in $a_{zx} \cdot m$. The generators $z$ are independent, and computed in parallel.
    fn precomposition_matrix(
        &self,
        src_s: i32,
        src_t: i32,
        tgt_s: i32,
        tgt_t: i32,
        get_image: impl Fn(i32, usize) -> FpVector + Sync,
    ) -> Matrix {
        let p = self.resolution.prime();
        let rows = self.cochain_basis(src_s, src_t);
        let cols = self.cochain_basis(tgt_s, tgt_t);
        let mut matrix = Matrix::new(p, rows.len(), cols.len());
        let source_module = self.resolution.module(src_s);
        let shift = tgt_t - src_t;

        // The first row of each generator x of P_{src_s}; its rows for M's basis follow it.
        let row_base: std::collections::HashMap<(i32, usize), usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, b)| b.2 == 0)
            .map(|(r, b)| ((b.0, b.1), r))
            .collect();
        // The columns of each generator z of P_{tgt_s}, contiguous.
        let mut groups = Vec::new();
        let mut c0 = 0;
        while c0 < cols.len() {
            let (t_z, z, _) = cols[c0];
            let mut c1 = c0;
            while c1 < cols.len() && (cols[c1].0, cols[c1].1) == (t_z, z) {
                c1 += 1;
            }
            groups.push((t_z, z, c0));
            c0 = c1;
        }

        let entries: Vec<Vec<(usize, usize, u32)>> = groups
            .into_maybe_par_iter()
            .map(|(t_z, z, col_base)| {
                let mut entries = Vec::new();
                let image_degree = t_z - shift;
                if image_degree < self.resolution.min_degree() {
                    return entries;
                }
                let mut image = get_image(t_z, z);
                if image.is_zero() {
                    return entries;
                }
                // A stored value can predate generators added later in its degree, on which it
                // vanishes.
                image.extend_len(source_module.dimension(image_degree));
                let target_dim = self.comodule_dimension(tgt_t - t_z);
                let mut acted = FpVector::new(p, target_dim);
                for (idx, c) in image.iter_nonzero() {
                    let og = source_module.index_to_op_gen(image_degree, idx);
                    let x = (og.generator_degree, og.generator_index);
                    let Some(&base) = row_base.get(&x) else {
                        continue;
                    };
                    let m_degree = src_t - og.generator_degree;
                    for m in 0..self.comodule_dimension(m_degree) {
                        // The identity is applied directly, not trusted to every comodule's action.
                        if og.operation_degree == 0 {
                            entries.push((base + m, col_base + m, c));
                            continue;
                        }
                        acted.set_to_zero();
                        self.comodule.act_on_basis(
                            acted.as_slice_mut(),
                            c,
                            og.operation_degree,
                            og.operation_index,
                            m_degree,
                            m,
                        );
                        for (m2, v) in acted.iter_nonzero() {
                            entries.push((base + m, col_base + m2, v));
                        }
                    }
                }
                entries
            })
            .collect();
        for (row, col, v) in entries.into_iter().flatten() {
            matrix.row_mut(row).add_basis_element(col, v);
        }
        matrix
    }
}

impl<CC, M> ExtDifferential for CotorDifferential<CC, M>
where
    CC: FreeChainComplex,
    M: Comodule<Algebra = CC::Algebra>,
{
    fn shift(&self) -> Bidegree {
        // δ: (s, t) → (s + 1, t), i.e. (n, s) → (n - 1, s + 1).
        Bidegree::n_s(-1, 1)
    }

    fn has_own_cochains(&self) -> bool {
        true
    }

    fn dimension(&self, b: Bidegree) -> Option<usize> {
        if b.s() < 0 {
            return Some(0);
        }
        if !self.computed(b.s(), b.t()) {
            return None;
        }
        Some(self.cochain_basis(b.s(), b.t()).len())
    }

    fn matrix(&self, b: Bidegree) -> Option<Matrix> {
        if let Some(m) = self.matrix_cache.get(&b) {
            return Some((**m).clone());
        }
        let (s, t) = (b.s(), b.t());
        if s < 0 {
            let cols = ExtDifferential::dimension(self, b + self.shift())?;
            return Some(Matrix::new(self.resolution.prime(), 0, cols));
        }
        if !self.computed(s, t) || !self.computed(s + 1, t) {
            return None;
        }
        let d = self.resolution.differential(s + 1);
        let matrix = self.precomposition_matrix(s, t, s + 1, t, |t_z, z| d.output(t_z, z).clone());
        Some(
            (**self
                .matrix_cache
                .entry(b)
                .or_insert_with(|| Arc::new(matrix)))
            .clone(),
        )
    }
}

impl<CC, M> CochainCup<CC> for CotorDifferential<CC, M>
where
    CC: FreeChainComplex,
    M: Comodule<Algebra = CC::Algebra>,
{
    /// [`CotorDifferential`]'s precomposition, with `map` in place of the differential.
    fn cup_matrix(
        &self,
        map: &FreeModuleHomomorphism<CC::Module>,
        src: Bidegree,
        target: Bidegree,
    ) -> Matrix {
        self.precomposition_matrix(src.s(), src.t(), target.s(), target.t(), |t_z, z| {
            map.output(t_z, z).clone()
        })
    }
}

/// $\mathrm{Cotor}(M, k) = \Ext_A(k, M)$ for a comodule $M$, as a module over `algebra`, with the
/// products and Massey products of [`ExtModule`] through [`CotorDifferential`].
pub fn cotor_ext<CC, M>(algebra: Arc<ExtAlgebra<CC>>, comodule: Arc<M>) -> ExtModule<CC>
where
    CC: FreeChainComplex + 'static,
    M: Comodule<Algebra = CC::Algebra>,
{
    let engine = Arc::new(CotorDifferential::new(
        Arc::clone(algebra.resolution()),
        comodule,
    ));
    ExtModule::over_unit(algebra)
        .with_differential(Arc::clone(&engine) as Arc<dyn ExtDifferential>)
        .with_cup(engine as Arc<dyn CochainCup<CC>>)
}

/// The dual $N^\vee$ of a finite module $N$, as a comodule: the basis dual to $N$'s, in the same
/// degrees, with $a \cdot f = f \circ \chi(a)$, that is $a \cdot f_c = \sum_b [n_c \in \chi(a)
/// n_b] f_b$.
///
/// Its Cotor is $\Ext_A(N, k)$. The vector-space dual of a module is a left comodule, and the
/// antipode makes it the right one that a [`Comodule`] presents.
///
/// # Panics
/// If the prime is odd, where [`Antipode`] is not implemented.
pub fn dual_comodule<A: Bialgebra>(module: &FDModule<A>) -> FiniteComodule<A> {
    let algebra = module.algebra();
    let p = algebra.prime();
    let (min, max) = (module.min_degree(), module.max_degree().unwrap());
    algebra.compute_basis(max - min);
    let antipode = Antipode::new(Arc::clone(&algebra));
    let dims = bivec::BiVec::from_vec(min, (min..=max).map(|d| module.dimension(d)).collect());
    let mut dual = FiniteComodule::new(Arc::clone(&algebra), format!("D({module})"), dims);
    for d in min..=max {
        for n in 1..=d - min {
            for a in 0..algebra.dimension(n) {
                let chi_a = antipode.apply(n, a);
                // chi(a) n_b for each basis element n_b of degree d - n.
                let products: Vec<FpVector> = (0..module.dimension(d - n))
                    .map(|b| {
                        let mut v = FpVector::new(p, module.dimension(d));
                        for (r, c) in chi_a.iter_nonzero() {
                            module.act_on_basis(v.as_slice_mut(), c, n, r, d - n, b);
                        }
                        v
                    })
                    .collect();
                for c in 0..module.dimension(d) {
                    let image: Vec<u32> = products.iter().map(|v| v.entry(c)).collect();
                    dual.set_action(n, a, d, c, &image);
                }
            }
        }
    }
    dual
}

#[cfg(test)]
mod tests {
    use algebra::{Algebra, SteenrodAlgebra, module::FDModule};
    use fp::prime::TWO;
    use sseq::coordinates::{BidegreeElement, BidegreeGenerator};

    use super::*;
    use crate::{
        chain_complex::ChainComplex, ext_algebra::tensor_resolution_ext, utils::construct_standard,
    };

    /// The resolution of $\mathbb{F}_2$ through `(s_max, t_max)`, with its algebra's basis.
    fn sphere(s_max: i32, t_max: i32) -> Arc<crate::resolution::MuResolution<false, crate::CCC>> {
        let s2 = Arc::new(construct_standard::<false, _, _>("S_2", None).unwrap());
        s2.compute_through_bidegree(Bidegree::s_t(s_max, t_max));
        s2.algebra().compute_basis(t_max + 1);
        s2
    }

    /// The finite module `name` over `algebra`, basis computed through `t_max`.
    fn finite_module(
        algebra: &Arc<SteenrodAlgebra>,
        name: &str,
        t_max: i32,
    ) -> Arc<FDModule<SteenrodAlgebra>> {
        let m = Arc::new(
            FDModule::from_json(
                Arc::clone(algebra),
                &crate::utils::parse_module_name(name).unwrap(),
            )
            .unwrap(),
        );
        m.compute_basis(t_max);
        m
    }

    /// The Cotor of $N^\vee$ is $\Ext_A(N, \mathbb{F}_2)$: it matches a minimal resolution of $N$
    /// and the untwisted tensor resolution of $N$, in every bidegree of the range. The dual is checked
    /// to be a comodule first.
    #[test]
    fn cotor_of_dual_matches_direct_and_tensor() {
        let (nn, ss) = (16, 6);
        let t_max = nn + ss;
        let s2 = sphere(ss + 1, t_max + 8);
        let ring = Arc::new(ExtAlgebra::new(Arc::clone(&s2)));
        for name in ["C2", "Joker", "DA1", "RP4"] {
            let module = finite_module(&s2.algebra(), name, t_max + 8);
            let dual = dual_comodule(&module);
            algebra::comodule::check_associativity(&dual, module.max_degree().unwrap())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let cotor = cotor_ext(Arc::clone(&ring), Arc::new(dual));
            let tensor = tensor_resolution_ext(Arc::clone(&ring), Arc::clone(&module));
            let direct = Arc::new(construct_standard::<false, _, _>(name, None).unwrap());
            direct.compute_through_stem(Bidegree::n_s(nn, ss));
            let mut nonzero = 0;
            for n in 0..=nn {
                for s in 0..=ss {
                    let b = Bidegree::n_s(n, s);
                    let want = direct.number_of_gens_in_bidegree(b);
                    assert_eq!(cotor.cohomology_dimension(b), Some(want), "{name} at {b}");
                    assert_eq!(tensor.cohomology_dimension(b), Some(want), "{name} at {b}");
                    nonzero += usize::from(want > 0);
                }
            }
            assert!(nonzero > 10, "{name}: only {nonzero} nonzero bidegrees");
            eprintln!("{name}: {nonzero} nonzero bidegrees agree");
        }
    }

    /// The coregular comodule $A_*$, through degree `top`, has Cotor $\mathbb{F}_2$ in bidegree
    /// zero and nothing else in internal degrees up to `top`, where the truncation is invisible.
    #[test]
    fn cotor_of_coregular_is_the_ground_field() {
        let top = 14;
        let s2 = sphere(6, top);
        let ring = Arc::new(ExtAlgebra::new(Arc::clone(&s2)));
        let coregular = Arc::new(FiniteComodule::coregular(s2.algebra(), top));
        let cotor = cotor_ext(ring, coregular);
        for t in 0..=top {
            for s in 0..=5 {
                let want = usize::from((s, t) == (0, 0));
                assert_eq!(
                    cotor.cohomology_dimension(Bidegree::s_t(s, t)),
                    Some(want),
                    "(s, t) = ({s}, {t})"
                );
            }
        }
    }

    /// Products by `h0` and `h1` on the Cotor of $C2^\vee$ have the ranks of those on a minimal
    /// resolution of `C2`, the bases being different.
    #[test]
    fn cotor_products_match_direct_c2() {
        let (nn, ss) = (10, 5);
        let t_max = nn + ss + 6;
        let s2 = sphere(ss + 3, t_max);
        let ring = Arc::new(ExtAlgebra::new(Arc::clone(&s2)));
        let module = finite_module(&s2.algebra(), "C2", t_max);
        let cotor = cotor_ext(Arc::clone(&ring), Arc::new(dual_comodule(&module)));
        let c2 = Arc::new(construct_standard::<false, _, _>("C2", None).unwrap());
        c2.compute_through_stem(Bidegree::n_s(nn + 2, ss + 3));
        let direct = ExtModule::new(Arc::clone(&c2), Arc::clone(&ring));

        let rank = |dim: usize, tdim: usize, f: &mut dyn FnMut(usize) -> FpVector| {
            if dim == 0 || tdim == 0 {
                return 0;
            }
            Matrix::from_rows(TWO, (0..dim).map(f).collect(), tdim).row_reduce()
        };
        let mut nonzero = 0;
        for h in [
            BidegreeGenerator::new(Bidegree::n_s(0, 1), 0),
            BidegreeGenerator::new(Bidegree::n_s(1, 1), 0),
        ] {
            let x = ring.generator(h);
            for n in 0..=nn {
                for s in 0..=ss {
                    let b = Bidegree::n_s(n, s);
                    let target = b + h.degree();
                    let (d, td) = (direct.dimension(b), direct.dimension(target));
                    assert_eq!(cotor.cohomology_dimension(b), Some(d), "at {b}");
                    assert_eq!(cotor.cohomology_dimension(target), Some(td), "at {target}");
                    let via = |m: &ExtModule<_>| {
                        rank(d, td, &mut |i| {
                            m.try_multiply(&m.generator(BidegreeGenerator::new(b, i)), &x)
                                .map(BidegreeElement::into_vec)
                                .expect("in range")
                        })
                    };
                    let r = via(&cotor);
                    assert_eq!(r, via(&direct), "rank of {h} at {b}");
                    nonzero += usize::from(r > 0);
                }
            }
        }
        assert!(nonzero > 5, "only {nonzero} nonzero products compared");
        eprintln!("{nonzero} nonzero product ranks agree");
    }
}
