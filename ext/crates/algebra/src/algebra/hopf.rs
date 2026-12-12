//! The antipode and the full coproduct of a connected graded bialgebra.

use std::{collections::HashMap, sync::Arc};

use dashmap::DashMap;
use fp::{
    prime::{Prime, ValidPrime},
    vector::FpVector,
};
use sseq::coordinates::MultiDegreeGenerator;

use crate::algebra::Bialgebra;

/// The Hopf antipode $\chi\colon A \to A$ of a connected graded bialgebra, computed generically and
/// memoised.
///
/// For a connected graded Hopf algebra the antipode is determined by
/// $\sum_{(x)} \chi(x_{(1)}) x_{(2)} = \varepsilon(x)$, which at $p = 2$ unrolls to the recursion
/// $$ \chi(x) = x + \sum_{\text{mid}} \chi(x_{(1)})\, x_{(2)}, $$
/// the sum over coproduct terms with $0 < |x_{(1)}| < |x|$. We only ever need $\chi$ on the
/// [`Bialgebra::decompose`] atoms (via the anti-homomorphism property $\chi(ab) = \chi(b)\chi(a)$),
/// whose coproducts are directly available.
///
/// Implemented only at $p = 2$, where all Hopf signs are $+$.
pub struct Antipode<A: Bialgebra> {
    algebra: Arc<A>,
    /// A basis element → its $\chi$, as a vector over the algebra basis in its degree.
    cache: DashMap<MultiDegreeGenerator<1>, FpVector>,
}

impl<A: Bialgebra> Antipode<A> {
    /// The antipode of `algebra`.
    ///
    /// # Panics
    /// If `algebra` is not at `p = 2`. Every entry point into the untwisted tensor resolution
    /// builds an `Antipode`, so they all inherit this restriction.
    pub fn new(algebra: Arc<A>) -> Self {
        assert_eq!(
            algebra.prime(),
            ValidPrime::new(2),
            "Antipode is currently implemented only at p = 2"
        );
        Self {
            algebra,
            cache: DashMap::new(),
        }
    }

    /// The prime of the algebra.
    fn prime(&self) -> ValidPrime {
        self.algebra.prime()
    }

    /// $\chi$ of the basis element `x`, as a vector over the algebra basis in its degree. Requires
    /// the algebra basis computed through that degree.
    pub fn apply(&self, x: MultiDegreeGenerator<1>) -> FpVector {
        let (degree, idx) = (x.t(), x.idx());
        if degree == 0 {
            let mut v = FpVector::new(self.prime(), self.algebra.dimension(0));
            v.add_basis_element(idx, 1);
            return v;
        }
        if let Some(v) = self.cache.get(&x) {
            return v.clone();
        }

        // χ(x) = χ(atom_1) · χ(atom_2) · … in acting order, since χ is an anti-homomorphism and
        // `decompose` lists the factors in the order they act (rightmost algebra factor first).
        let atoms = self.algebra.decompose(degree, idx);
        let result = if atoms.len() == 1 {
            // `x` is itself an atom (a single generator whose product is `x`); use the recursion.
            self.apply_atom(x)
        } else {
            let mut acc = FpVector::new(self.prime(), self.algebra.dimension(0));
            acc.add_basis_element(0, 1);
            let mut acc_deg = 0;
            for &(a_deg, a_idx) in &atoms {
                let chi_atom = self.apply(MultiDegreeGenerator::new(a_deg, a_idx));
                let out_deg = acc_deg + a_deg;
                let mut next = FpVector::new(self.prime(), self.algebra.dimension(out_deg));
                for (l_idx, l_coeff) in acc.iter_nonzero() {
                    for (r_idx, r_coeff) in chi_atom.iter_nonzero() {
                        self.algebra.multiply_basis_elements(
                            next.as_slice_mut(),
                            l_coeff * r_coeff,
                            acc_deg,
                            l_idx,
                            a_deg,
                            r_idx,
                        );
                    }
                }
                acc = next;
                acc_deg = out_deg;
            }
            acc
        };

        self.cache.entry(x).or_insert(result).value().clone()
    }

    /// $\chi$ of a single [`decompose`](Bialgebra::decompose) atom, via the recursion
    /// $\chi(g) = g + \sum_{\text{mid}} \chi(g_{(1)}) g_{(2)}$ over its coproduct.
    fn apply_atom(&self, x: MultiDegreeGenerator<1>) -> FpVector {
        let (degree, idx) = (x.t(), x.idx());
        let mut result = FpVector::new(self.prime(), self.algebra.dimension(degree));
        result.add_basis_element(idx, 1);
        for (l_deg, l_idx, r_deg, r_idx) in self.algebra.coproduct(degree, idx) {
            // Skip the two boundary terms g ⊗ 1 (l_deg == degree) and 1 ⊗ g (l_deg == 0).
            if l_deg == 0 || l_deg == degree {
                continue;
            }
            let chi_left = self.apply(MultiDegreeGenerator::new(l_deg, l_idx));
            for (j, coeff) in chi_left.iter_nonzero() {
                self.algebra.multiply_basis_elements(
                    result.as_slice_mut(),
                    coeff,
                    l_deg,
                    j,
                    r_deg,
                    r_idx,
                );
            }
        }
        result
    }

    /// $\chi$ of a general algebra element `elt` of degree `degree` (linear extension).
    pub fn apply_element(&self, degree: i32, elt: FpVector) -> FpVector {
        let mut out = FpVector::new(self.prime(), self.algebra.dimension(degree));
        for (idx, coeff) in elt.iter_nonzero() {
            out.as_slice_mut().add(
                self.apply(MultiDegreeGenerator::new(degree, idx))
                    .as_slice(),
                coeff,
            );
        }
        out
    }
}

/// A term $x_{(1)} \otimes x_{(2)}$ of a coproduct, as its two basis elements.
pub type CoproductTerm = (MultiDegreeGenerator<1>, MultiDegreeGenerator<1>);

/// The full coproduct $\Delta(x) = \sum_{(x)} x_{(1)} \otimes x_{(2)}$ of a basis element,
/// memoised.
///
/// At $p = 2$ every term has coefficient $1$, so a coproduct is a *set* of pairs of basis elements
/// $(x_{(1)}, x_{(2)})$. It is obtained by folding the coproducts of the
/// [`decompose`](Bialgebra::decompose) atoms in $A \otimes A$ — the same route the [`Antipode`]
/// uses, but keeping *all* terms (including the two boundary terms $x \otimes 1$ and $1 \otimes
/// x$).
pub struct FullCoproduct<A: Bialgebra> {
    algebra: Arc<A>,
    /// A basis element → the terms of its coproduct.
    cache: DashMap<MultiDegreeGenerator<1>, Arc<[CoproductTerm]>>,
}

impl<A: Bialgebra> FullCoproduct<A> {
    /// The full coproduct of `algebra`.
    pub fn new(algebra: Arc<A>) -> Self {
        Self {
            algebra,
            cache: DashMap::new(),
        }
    }

    /// $\Delta$ of the basis element `x`, as its terms $x_{(1)} \otimes x_{(2)}$. Requires the
    /// algebra basis computed through the degree of `x`.
    pub fn terms(&self, x: MultiDegreeGenerator<1>) -> Arc<[CoproductTerm]> {
        let (degree, idx) = (x.t(), x.idx());
        if degree == 0 {
            // Δ(1) = 1 ⊗ 1 (the unit is grouplike).
            let one = MultiDegreeGenerator::new(0, 0);
            return Arc::new([(one, one)]);
        }
        if let Some(v) = self.cache.get(&x) {
            return Arc::clone(&v);
        }

        let p = self.algebra.prime();
        // Δ as a map (l_deg, l_idx, r_deg, r_idx) → coeff, seeded with the unit 1 ⊗ 1.
        let mut terms: HashMap<(i32, usize, i32, usize), u32> = HashMap::new();
        terms.insert((0, 0, 0, 0), 1);
        // `decompose` lists the factors in the order they act, so each later factor multiplies on
        // the left.
        for (a_deg, a_idx) in self.algebra.decompose(degree, idx) {
            let mut next: HashMap<(i32, usize, i32, usize), u32> = HashMap::new();
            for (&(ll, li, rl, ri), &c) in &terms {
                for (cl, cli, cr, cri) in self.algebra.coproduct(a_deg, a_idx) {
                    // (cl ⊗ cr) · (ll ⊗ rl) = (cl · ll) ⊗ (cr · rl).
                    let mut left = FpVector::new(p, self.algebra.dimension(ll + cl));
                    self.algebra
                        .multiply_basis_elements(left.as_slice_mut(), 1, cl, cli, ll, li);
                    let mut right = FpVector::new(p, self.algebra.dimension(rl + cr));
                    self.algebra
                        .multiply_basis_elements(right.as_slice_mut(), 1, cr, cri, rl, ri);
                    for (lj, lc) in left.iter_nonzero() {
                        for (rj, rc) in right.iter_nonzero() {
                            *next.entry((ll + cl, lj, rl + cr, rj)).or_insert(0) += c * lc * rc;
                        }
                    }
                }
            }
            terms = next;
        }
        let result: Arc<[CoproductTerm]> = terms
            .into_iter()
            .filter(|&(_, c)| c % p.as_u32() != 0)
            .map(|((ld, li, rd, ri), _)| {
                (
                    MultiDegreeGenerator::new(ld, li),
                    MultiDegreeGenerator::new(rd, ri),
                )
            })
            .collect();
        Arc::clone(self.cache.entry(x).or_insert(result).value())
    }
}

#[cfg(test)]
mod tests {
    use fp::prime::TWO;

    use super::*;
    use crate::algebra::{AdemAlgebra, Algebra, MilnorAlgebra};

    /// Over the Adem basis `Sq²Sq¹` decomposes into two factors, so its coproduct depends on the
    /// order they are multiplied in: `Δ(Sq²Sq¹) = Δ(Sq²)Δ(Sq¹)` has the term `Sq²Sq¹ ⊗ 1`, where
    /// `Δ(Sq¹)Δ(Sq²) = Δ(Sq³)` would have `Sq³ ⊗ 1`.
    #[test]
    fn coproduct_multiplies_adem_factors_in_order() {
        let algebra = Arc::new(AdemAlgebra::new(TWO, false));
        algebra.compute_basis(3);
        let idx = |ps: &[u32]| {
            (0..algebra.dimension(3))
                .find(|&i| algebra.basis_element_from_index(3, i).ps == ps)
                .unwrap()
        };
        let (sq3, sq2sq1) = (idx(&[3]), idx(&[2, 1]));

        let terms =
            FullCoproduct::new(Arc::clone(&algebra)).terms(MultiDegreeGenerator::new(3, sq2sq1));
        let mut terms: Vec<(i32, usize, i32, usize)> = terms
            .iter()
            .map(|(l, r)| (l.t(), l.idx(), r.t(), r.idx()))
            .collect();
        terms.sort();
        let mut expected = vec![
            (0, 0, 3, sq2sq1),
            (1, 0, 2, 0),
            (2, 0, 1, 0),
            (3, sq2sq1, 0, 0),
        ];
        expected.sort();
        assert_eq!(terms, expected);
        assert!(!terms.contains(&(3, sq3, 0, 0)));
    }

    /// χ fixes the primitive degree-1 generator, and χ² = id since `A` is cocommutative.
    ///
    /// Both checks are independent of the basis, so they run over the Milnor and Adem bases.
    fn check_low_degree_and_involution<A: Bialgebra>(algebra: Arc<A>) {
        let max = 10;
        algebra.compute_basis(max + 1);
        let chi = Antipode::new(Arc::clone(&algebra));
        assert_eq!(algebra.dimension(1), 1);
        let mut deg1 = FpVector::new(TWO, 1);
        deg1.add_basis_element(0, 1);
        assert_eq!(
            chi.apply(MultiDegreeGenerator::new(1, 0)),
            deg1,
            "χ fixes the primitive degree-1 generator"
        );

        for degree in 0..=max {
            for idx in 0..algebra.dimension(degree) {
                let chi_x = chi.apply(MultiDegreeGenerator::new(degree, idx));
                let chi_chi_x = chi.apply_element(degree, chi_x);
                let mut x = FpVector::new(TWO, algebra.dimension(degree));
                x.add_basis_element(idx, 1);
                assert_eq!(chi_chi_x, x, "χ² = id at degree {degree}, idx {idx}");
            }
        }
    }

    /// Σ χ(x_(1)) x_(2) = ε(x)·1 for every positive-degree basis element x through degree 10.
    fn check_hopf_identity<A: Bialgebra>(algebra: Arc<A>) {
        let max = 10;
        algebra.compute_basis(max + 1);
        let chi = Antipode::new(Arc::clone(&algebra));
        let coproduct = FullCoproduct::new(Arc::clone(&algebra));
        for degree in 1..=max {
            for idx in 0..algebra.dimension(degree) {
                let mut acc = FpVector::new(TWO, algebra.dimension(degree));
                for &(l, r) in coproduct
                    .terms(MultiDegreeGenerator::new(degree, idx))
                    .iter()
                {
                    let chi_left = chi.apply(l);
                    for (j, coeff) in chi_left.iter_nonzero() {
                        algebra.multiply_basis_elements(
                            acc.as_slice_mut(),
                            coeff,
                            l.t(),
                            j,
                            r.t(),
                            r.idx(),
                        );
                    }
                }
                assert!(
                    acc.is_zero(),
                    "Hopf identity failed at degree {degree}, idx {idx}: {acc:?}"
                );
            }
        }
    }

    /// [`check_low_degree_and_involution`] over the Milnor and Adem bases.
    #[test]
    fn antipode_low_degree_and_involution() {
        check_low_degree_and_involution(Arc::new(MilnorAlgebra::new(TWO, false)));
        check_low_degree_and_involution(Arc::new(AdemAlgebra::new(TWO, false)));
    }

    /// [`check_hopf_identity`] over the Milnor and Adem bases.
    #[test]
    fn antipode_hopf_identity() {
        check_hopf_identity(Arc::new(MilnorAlgebra::new(TWO, false)));
        check_hopf_identity(Arc::new(AdemAlgebra::new(TWO, false)));
    }
}
