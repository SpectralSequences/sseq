use std::sync::Arc;

use fp::{
    prime::ValidPrime,
    vector::{FpSlice, FpSliceMut},
};
use sseq::coordinates::MultiDegreeGenerator;

use crate::algebra::Algebra;

/// A bounded-below comodule of finite type over the dual of [`Self::Algebra`], presented as a
/// left module over that algebra whose operations lower degree.
///
/// A right comodule $\psi\colon M \to M \otimes \Gamma$ over $\Gamma = A^\vee$ is the same thing as
/// a locally finite left $A$-module through $a \cdot m = \sum m_i \langle a, \gamma_i \rangle$
/// where $\psi(m) = \sum m_i \otimes \gamma_i$; an operation of degree $n$ takes degree $d$ to
/// degree $d - n$. A left comodule becomes a right one through the antipode. With $C$ a free
/// resolution of the ground field over $A$, $\mathrm{Hom}_A(C, M)$ then computes
/// $\mathrm{Cotor}_\Gamma(M, \mathbb{F}_p) = \mathrm{Ext}_A(\mathbb{F}_p, M)$.
///
/// This is not a [`Module`](crate::module::Module): a module is bounded below with operations
/// raising degree, and the dual of an infinite comodule such as $\mathbb{F}_2[v_0, v_1, \dots]$ is
/// unbounded below.
pub trait Comodule: std::fmt::Display + Send + Sync + 'static {
    type Algebra: Algebra;

    /// The algebra acting, dual to the coalgebra coacting.
    fn algebra(&self) -> Arc<Self::Algebra>;

    /// The lowest degree in which the comodule is nonzero.
    fn min_degree(&self) -> i32;

    /// Computes whatever is needed to answer queries in degrees up to `degree`. Idempotent.
    #[allow(unused_variables)]
    fn compute_basis(&self, degree: i32) {}

    /// The highest degree in which queries can be answered.
    fn max_computed_degree(&self) -> i32;

    /// The dimension in `degree`.
    fn dimension(&self, degree: i32) -> usize;

    /// The name of the basis element `x`.
    fn basis_element_to_string(&self, x: MultiDegreeGenerator<1>) -> String;

    /// Adds `coeff` times the image of the basis element `x` under the basis operation `op` to
    /// `result`, which lives in degree `x.t() - op.t()`.
    fn act_on_basis(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: MultiDegreeGenerator<1>,
        x: MultiDegreeGenerator<1>,
    );

    /// The prime.
    fn prime(&self) -> ValidPrime {
        self.algebra().prime()
    }

    /// A degree above which the comodule is zero, if there is one.
    fn max_degree(&self) -> Option<i32> {
        None
    }

    /// [`Self::act_on_basis`] on a general element `input` of `degree`.
    fn act(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        op: MultiDegreeGenerator<1>,
        degree: i32,
        input: FpSlice,
    ) {
        let p = self.prime();
        for (i, v) in input.iter_nonzero() {
            let x = MultiDegreeGenerator::new(degree, i);
            self.act_on_basis(result.copy(), coeff * v % p, op, x);
        }
    }
}
