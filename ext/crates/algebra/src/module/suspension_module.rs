use std::sync::Arc;

use fp::vector::FpSliceMut;

use crate::{
    element::{AlgebraBasisElement, AlgebraElementRef, ModuleBasisElement, ModuleElementRef},
    module::{Module, ZeroModule},
};

pub struct SuspensionModule<M: Module> {
    inner: Arc<M>,
    shift: i32,
}

impl<M: Module> SuspensionModule<M> {
    pub fn new(inner: Arc<M>, shift: i32) -> Self {
        Self { inner, shift }
    }

    /// The basis element of the inner module that `x` is the suspension of.
    fn unshift_basis(&self, x: ModuleBasisElement) -> ModuleBasisElement {
        ModuleBasisElement::new(x.degree() - self.shift, x.idx())
    }

    /// The element of the inner module that `x` is the suspension of.
    fn unshift<'a>(&self, x: ModuleElementRef<'a>) -> ModuleElementRef<'a> {
        ModuleElementRef::new(x.degree() - self.shift, x.vec())
    }
}

impl<M: Module> std::fmt::Display for SuspensionModule<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.shift == 0 {
            self.inner.fmt(f)
        } else {
            self.inner.fmt(f)?;
            write!(f, "[{}]", self.shift)
        }
    }
}

impl<M: Module> Module for SuspensionModule<M> {
    type Algebra = M::Algebra;

    fn compute_basis(&self, degree: i32) {
        self.inner.compute_basis(degree - self.shift);
    }

    fn is_unit(&self) -> bool {
        self.shift == 0 && self.inner.is_unit()
    }

    fn prime(&self) -> fp::prime::ValidPrime {
        self.inner.prime()
    }

    fn max_degree(&self) -> Option<i32> {
        self.inner.max_degree().map(|x| x + self.shift)
    }

    fn max_generator_degree(&self) -> Option<i32> {
        self.inner.max_degree().map(|x| x + self.shift)
    }

    fn total_dimension(&self) -> usize {
        self.inner.total_dimension()
    }

    fn act(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        input: ModuleElementRef<'_>,
    ) {
        self.inner.act(result, coeff, op, self.unshift(input));
    }

    fn act_by_element(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraElementRef<'_>,
        input: ModuleElementRef<'_>,
    ) {
        self.inner
            .act_by_element(result, coeff, op, self.unshift(input));
    }

    fn act_by_element_on_basis(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraElementRef<'_>,
        x: ModuleBasisElement,
    ) {
        self.inner
            .act_by_element_on_basis(result, coeff, op, self.unshift_basis(x));
    }

    fn element_to_string(&self, element: ModuleElementRef<'_>) -> String {
        self.inner.element_to_string(self.unshift(element))
    }

    fn algebra(&self) -> std::sync::Arc<Self::Algebra> {
        self.inner.algebra()
    }

    fn min_degree(&self) -> i32 {
        self.inner.min_degree() + self.shift
    }

    fn max_computed_degree(&self) -> i32 {
        self.inner.max_computed_degree() + self.shift
    }

    fn dimension(&self, degree: i32) -> usize {
        self.inner.dimension(degree - self.shift)
    }

    fn act_on_basis(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        x: ModuleBasisElement,
    ) {
        self.inner
            .act_on_basis(result, coeff, op, self.unshift_basis(x));
    }

    fn basis_element_to_string(&self, x: ModuleBasisElement) -> String {
        self.inner.basis_element_to_string(self.unshift_basis(x))
    }
}

impl<M: ZeroModule> ZeroModule for SuspensionModule<M> {
    fn zero_module(algebra: Arc<Self::Algebra>, min_degree: i32) -> Self {
        let inner = Arc::new(M::zero_module(algebra, min_degree));
        Self { inner, shift: 0 }
    }
}
