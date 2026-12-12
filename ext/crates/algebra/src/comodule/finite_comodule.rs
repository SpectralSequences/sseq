use std::sync::Arc;

use bivec::BiVec;
use fp::vector::{FpSliceMut, FpVector};
use sseq::coordinates::MultiDegreeGenerator;

use super::Comodule;
use crate::{
    algebra::{Algebra, Antipode, Bialgebra},
    module::{FDModule, Module},
};

/// A finite comodule, with the action of every operation stored as a vector.
pub struct FiniteComodule<A: Algebra> {
    algebra: Arc<A>,
    name: String,
    graded_dimension: BiVec<usize>,
    /// `actions[d][n - 1][op][i]` is the image of basis element `i` of degree `d` under operation
    /// `op` of degree `n`, in degree `d - n`; operations of degree zero act as the identity.
    actions: BiVec<Vec<Vec<Vec<FpVector>>>>,
}

impl<A: Algebra> std::fmt::Display for FiniteComodule<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

impl<A: Algebra> FiniteComodule<A> {
    /// The comodule with the given dimensions and zero action, to be filled with
    /// [`Self::set_action`].
    pub fn new(algebra: Arc<A>, name: String, graded_dimension: BiVec<usize>) -> Self {
        let min = graded_dimension.min_degree();
        let max = graded_dimension.max_degree();
        algebra.compute_basis(max - min);
        let p = algebra.prime();
        let mut actions = BiVec::with_capacity(min, max + 1);
        for d in min..=max {
            let dim = graded_dimension[d];
            actions.push(
                (1..=d - min)
                    .map(|n| {
                        let target_dim = graded_dimension[d - n];
                        (0..algebra.dimension(n))
                            .map(|_| (0..dim).map(|_| FpVector::new(p, target_dim)).collect())
                            .collect()
                    })
                    .collect(),
            );
        }
        Self {
            algebra,
            name,
            graded_dimension,
            actions,
        }
    }

    /// Sets the image of the basis element `x` under the basis operation `op`, of positive degree.
    pub fn set_action(
        &mut self,
        op: MultiDegreeGenerator<1>,
        x: MultiDegreeGenerator<1>,
        output: &[u32],
    ) {
        assert!(op.t() > 0);
        self.actions[x.t()][op.t() as usize - 1][op.idx()][x.idx()].copy_from_slice(output);
    }

    /// The image of the basis element `x` under the basis operation `op`, for `op` of positive
    /// degree and a nonzero target degree.
    pub fn action(&self, op: MultiDegreeGenerator<1>, x: MultiDegreeGenerator<1>) -> &FpVector {
        &self.actions[x.t()][op.t() as usize - 1][op.idx()][x.idx()]
    }

    /// The dual of the algebra in degrees up to `max_degree`, with $\langle b, a \cdot f \rangle =
    /// f(ba)$ on the basis dual to the algebra's.
    ///
    /// This is the coalgebra coacting on itself, truncated; the truncation is a subcomodule because
    /// the action lowers degree. Its Cotor is the ground field in degree zero, in every degree
    /// where the truncation is invisible.
    pub fn coregular(algebra: Arc<A>, max_degree: i32) -> Self {
        algebra.compute_basis(max_degree);
        let dims: BiVec<usize> =
            BiVec::from_vec(0, (0..=max_degree).map(|d| algebra.dimension(d)).collect());
        let mut m = Self::new(Arc::clone(&algebra), "coregular".to_string(), dims);
        let p = algebra.prime();
        for d in 1..=max_degree {
            for n in 1..=d {
                for a in 0..algebra.dimension(n) {
                    // a . f_c = sum over b of [coefficient of c in b a] f_b.
                    let products: Vec<FpVector> = (0..algebra.dimension(d - n))
                        .map(|b| {
                            let mut ba = FpVector::new(p, algebra.dimension(d));
                            algebra.multiply_basis_elements(ba.as_slice_mut(), 1, d - n, b, n, a);
                            ba
                        })
                        .collect();
                    let images: Vec<Vec<u32>> = (0..algebra.dimension(d))
                        .map(|c| products.iter().map(|ba| ba.entry(c)).collect())
                        .collect();
                    for (c, image) in images.iter().enumerate() {
                        let (op, x) = (
                            MultiDegreeGenerator::new(n, a),
                            MultiDegreeGenerator::new(d, c),
                        );
                        m.set_action(op, x, image);
                    }
                }
            }
        }
        m
    }
}

impl<A: Bialgebra> FiniteComodule<A> {
    /// The dual $N^\vee$ of a finite module $N$: the basis dual to $N$'s, in the same degrees, with
    /// $a \cdot f = f \circ \chi(a)$, that is $a \cdot f_c = \sum_b [n_c \in \chi(a) n_b] f_b$.
    ///
    /// The vector-space dual of a module is a left comodule, and the antipode makes it the right
    /// one that a [`Comodule`] presents. Its Cotor is $\mathrm{Ext}_A(N, \mathbb{F}_p)$.
    ///
    /// # Panics
    /// If the prime is odd, where [`Antipode`] is not implemented.
    pub fn dual(module: &FDModule<A>) -> Self {
        let chi = Antipode::new(module.algebra());
        Self::dual_by(module, &|a| chi.apply(a))
    }

    /// The dual of `module` with the basis operation $a$ acting through `op(a)`, the element of
    /// the same degree that takes its place.
    fn dual_by(module: &FDModule<A>, op: &dyn Fn(MultiDegreeGenerator<1>) -> FpVector) -> Self {
        let algebra = module.algebra();
        let p = algebra.prime();
        let (min, max) = (module.min_degree(), module.max_degree().unwrap());
        algebra.compute_basis(max - min);
        let dims = BiVec::from_vec(min, (min..=max).map(|d| module.dimension(d)).collect());
        let mut dual = Self::new(Arc::clone(&algebra), format!("D({module})"), dims);
        for d in min..=max {
            for n in 1..=d - min {
                for a in 0..algebra.dimension(n) {
                    let a = MultiDegreeGenerator::new(n, a);
                    let op_a = op(a);
                    // op(a) n_b for each basis element n_b of degree d - n.
                    let products: Vec<FpVector> = (0..module.dimension(d - n))
                        .map(|b| {
                            let mut v = FpVector::new(p, module.dimension(d));
                            for (r, c) in op_a.iter_nonzero() {
                                module.act_on_basis(v.as_slice_mut(), c, n, r, d - n, b);
                            }
                            v
                        })
                        .collect();
                    for c in 0..module.dimension(d) {
                        let image: Vec<u32> = products.iter().map(|v| v.entry(c)).collect();
                        dual.set_action(a, MultiDegreeGenerator::new(d, c), &image);
                    }
                }
            }
        }
        dual
    }
}

impl<A: Algebra> Comodule for FiniteComodule<A> {
    type Algebra = A;

    fn algebra(&self) -> Arc<A> {
        Arc::clone(&self.algebra)
    }

    fn min_degree(&self) -> i32 {
        self.graded_dimension.min_degree()
    }

    fn max_computed_degree(&self) -> i32 {
        i32::MAX
    }

    fn max_degree(&self) -> Option<i32> {
        Some(self.graded_dimension.max_degree())
    }

    fn dimension(&self, degree: i32) -> usize {
        if degree < self.graded_dimension.min_degree()
            || degree > self.graded_dimension.max_degree()
        {
            return 0;
        }
        self.graded_dimension[degree]
    }

    fn basis_element_to_string(&self, x: MultiDegreeGenerator<1>) -> String {
        format!("x{}_{}", x.t(), x.idx())
    }

    fn act_on_basis(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        op: MultiDegreeGenerator<1>,
        x: MultiDegreeGenerator<1>,
    ) {
        if op.t() == 0 {
            result.add_basis_element(x.idx(), coeff);
        } else if self.dimension(x.t() - op.t()) > 0 {
            result.add(self.action(op, x).as_slice(), coeff);
        }
    }
}

#[cfg(test)]
mod tests {
    use fp::prime::ValidPrime;
    use rstest::rstest;

    use super::*;
    use crate::{MilnorAlgebra, SteenrodAlgebra};

    /// The coregular comodule satisfies the module axiom $a (b m) = (a b) m$, at $p = 2$ and $p = 3$.
    #[rstest]
    #[case(2, 20)]
    #[case(3, 40)]
    fn coregular_is_a_module(#[case] p: u32, #[case] max_degree: i32) {
        let alg = Arc::new(MilnorAlgebra::new(ValidPrime::new(p), false));
        let m = FiniteComodule::coregular(alg, max_degree);
        crate::comodule::check_associativity(&m, max_degree).unwrap();
    }

    /// The finite module given by `json` over the Milnor algebra at $p = 2$.
    fn module(json: serde_json::Value) -> FDModule<SteenrodAlgebra> {
        let algebra = Arc::new(SteenrodAlgebra::from(MilnorAlgebra::new(
            ValidPrime::new(2),
            false,
        )));
        algebra.compute_basis(10);
        FDModule::from_json(algebra, &json).unwrap()
    }

    /// Cells in degrees 0, 2 and 3 with $Sq^1 Sq^2 x_0 = x_3$ and $Sq^2 Sq^1 x_0 = 0$, so the
    /// transpose of the action reverses a product that matters.
    fn ceta_cup_e3() -> serde_json::Value {
        serde_json::json!({
            "type": "finite dimensional module",
            "p": 2,
            "gens": {"x0": 0, "x2": 2, "x3": 3},
            "actions": ["Sq2 x0 = x2", "Sq1 x2 = x3"]
        })
    }

    /// The dual of a finite module through the antipode is a comodule.
    #[test]
    fn dual_is_a_comodule() {
        for json in [crate::tests::joker_json(), ceta_cup_e3()] {
            let n = module(json);
            let dual = FiniteComodule::dual(&n);
            crate::comodule::check_associativity(&dual, n.max_degree().unwrap()).unwrap();
        }
    }

    /// Without the antipode the transpose of the action is a right action, and fails the module
    /// axiom of a [`Comodule`]: the antipode in [`FiniteComodule::dual`] is needed.
    #[test]
    fn dual_needs_the_antipode() {
        let n = module(ceta_cup_e3());
        let naive = FiniteComodule::dual_by(&n, &|a| {
            let mut v = FpVector::new(ValidPrime::new(2), n.algebra().dimension(a.t()));
            v.add_basis_element(a.idx(), 1);
            v
        });
        assert!(crate::comodule::check_associativity(&naive, n.max_degree().unwrap()).is_err());
    }
}
