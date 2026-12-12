//! Finite fields over a prime.

use fp::{prime::ValidPrime, vector::FpSliceMut};

use crate::{
    algebra::{Algebra, Bialgebra, CoproductTerm},
    element::{AlgebraBasisElement, AlgebraElementRef},
};

/// $\mathbb{F}_p$, viewed as an [`Algebra`] over itself.
///
/// As an [`Algebra`], a field is one-dimensional, with basis element `1`.
/// It is also trivially a coalgebra via the trivial diagonal comultiplication,
/// and thus a [`Bialgebra`].
pub struct Field {
    prime: ValidPrime,
}

impl Field {
    /// Returns a new `Field` over the given prime `p`.
    pub fn new(p: ValidPrime) -> Self {
        Self { prime: p }
    }
}

impl std::fmt::Display for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "F_{}", self.prime)
    }
}

impl Algebra for Field {
    fn prime(&self) -> ValidPrime {
        self.prime
    }

    fn compute_basis(&self, _degree: i32) {}

    fn dimension(&self, degree: i32) -> usize {
        usize::from(degree == 0)
    }

    fn multiply_basis_elements(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        _r: AlgebraBasisElement,
        _s: AlgebraBasisElement,
    ) {
        result.add_basis_element(0, coeff)
    }

    fn default_filtration_one_products(&self) -> Vec<(String, AlgebraBasisElement)> {
        vec![]
    }

    fn basis_element_to_string(&self, b: AlgebraBasisElement) -> String {
        assert!(b.degree() == 0);
        "1".to_string()
    }

    fn element_to_string(&self, element: AlgebraElementRef<'_>) -> String {
        assert!(element.degree() == 0);
        format!("{}", element.vec().entry(0))
    }

    fn basis_element_from_string(&self, _elt: &str) -> Option<AlgebraBasisElement> {
        Some(AlgebraBasisElement::new(0, 0))
    }
}

impl Bialgebra for Field {
    fn coproduct(&self, _x: AlgebraBasisElement) -> Vec<CoproductTerm> {
        vec![(
            AlgebraBasisElement::new(1, 0),
            AlgebraBasisElement::new(1, 0),
        )]
    }

    fn decompose(&self, _x: AlgebraBasisElement) -> Vec<AlgebraBasisElement> {
        vec![AlgebraBasisElement::new(1, 0)]
    }
}
