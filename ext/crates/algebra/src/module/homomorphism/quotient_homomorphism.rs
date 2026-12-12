use std::sync::Arc;

use fp::vector::{FpSliceMut, FpVector};

use crate::{
    element::ModuleBasisElement,
    module::{Module, QuotientModule, homomorphism::ModuleHomomorphism},
};

pub struct QuotientHomomorphism<F: ModuleHomomorphism> {
    f: Arc<F>,
    s: Arc<QuotientModule<F::Source>>,
    t: Arc<QuotientModule<F::Target>>,
}

impl<F: ModuleHomomorphism> QuotientHomomorphism<F> {
    pub fn new(
        f: Arc<F>,
        s: Arc<QuotientModule<F::Source>>,
        t: Arc<QuotientModule<F::Target>>,
    ) -> Self {
        Self { f, s, t }
    }
}

impl<F: ModuleHomomorphism> ModuleHomomorphism for QuotientHomomorphism<F> {
    type Source = QuotientModule<F::Source>;
    type Target = QuotientModule<F::Target>;

    fn source(&self) -> Arc<Self::Source> {
        Arc::clone(&self.s)
    }

    fn target(&self) -> Arc<Self::Target> {
        Arc::clone(&self.t)
    }

    fn degree_shift(&self) -> i32 {
        self.f.degree_shift()
    }

    fn apply_to_basis_element(&self, result: FpSliceMut, coeff: u32, x: ModuleBasisElement) {
        let (input_degree, input_idx) = (x.degree(), x.idx());
        let output_degree = input_degree - self.degree_shift();
        let mut result_ = FpVector::new(self.prime(), self.t.module.dimension(output_degree));
        self.f.apply_to_basis_element(
            result_.as_slice_mut(),
            coeff,
            ModuleBasisElement::new(input_degree, self.s.basis_list[input_degree][input_idx]),
        );

        self.t.reduce(output_degree, result_.as_slice_mut());
        self.t
            .old_basis_to_new(output_degree, result, result_.as_slice());
    }
}

pub struct QuotientHomomorphismSource<F: ModuleHomomorphism> {
    f: Arc<F>,
    s: Arc<QuotientModule<F::Source>>,
}

impl<F: ModuleHomomorphism> QuotientHomomorphismSource<F> {
    pub fn new(f: Arc<F>, s: Arc<QuotientModule<F::Source>>) -> Self {
        Self { f, s }
    }
}

impl<F: ModuleHomomorphism> ModuleHomomorphism for QuotientHomomorphismSource<F> {
    type Source = QuotientModule<F::Source>;
    type Target = F::Target;

    fn source(&self) -> Arc<Self::Source> {
        Arc::clone(&self.s)
    }

    fn target(&self) -> Arc<Self::Target> {
        self.f.target()
    }

    fn degree_shift(&self) -> i32 {
        self.f.degree_shift()
    }

    fn apply_to_basis_element(&self, result: FpSliceMut, coeff: u32, x: ModuleBasisElement) {
        let (input_degree, input_idx) = (x.degree(), x.idx());
        self.f.apply_to_basis_element(
            result,
            coeff,
            ModuleBasisElement::new(input_degree, self.s.basis_list[input_degree][input_idx]),
        );
    }
}
