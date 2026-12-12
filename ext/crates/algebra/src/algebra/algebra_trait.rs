use enum_dispatch::enum_dispatch;
#[cfg(doc)]
use fp::vector::FpVector;
use fp::{prime::ValidPrime, vector::FpSliceMut};
use itertools::Itertools;

use crate::element::{AlgebraBasisElement, AlgebraElementRef};

/// A graded algebra over $\mathbb{F}_p$.
///
/// Each degree is finite dimensional, and equipped with a distinguished ordered basis. Basis
/// elements are [`AlgebraBasisElement`]s, a signed degree with an unsigned index, while a general
/// element of a given degree is an [`AlgebraElement`](crate::element::AlgebraElement), an
/// [`FpVector`] given in terms of that degree's basis, or an [`AlgebraElementRef`] borrowing one.
///
/// These algebras are frequently infinite-dimensional, so we must construct the representation
/// lazily. The function [`Algebra::compute_basis()`] will request that book-keeping information
/// be updated to perform computations up to the given degree; users must make sure to call
/// this function before performing other operations at that degree.
///
/// Algebras may have a distinguished set of generators; see [`GeneratedAlgebra`].
#[enum_dispatch]
pub trait Algebra: std::fmt::Display + Send + Sync + 'static {
    /// A name for the algebra to use in serialization operations. This defaults to "" for algebras
    /// that don't care about this problem.
    fn prefix(&self) -> &str {
        ""
    }

    /// A magic constant used to identify the algebra in save files. When working with the
    /// Milnor algebra, it is easy to forget to specify the algebra and load Milnor save files
    /// with the Adem basis. If we somehow manage to resume computation, this can have
    /// disasterous consequences. So we store the magic in the save files.
    ///
    /// This defaults to 0 for other kinds of algebra that don't care about this problem.
    fn magic(&self) -> u32 {
        0
    }

    /// Returns the prime the algebra is over.
    fn prime(&self) -> ValidPrime;

    /// Computes basis elements up to and including `degree`.
    ///
    /// This function must be called by users before other functions that will involve operations
    /// at `degree`, so it should be used to update internal data structure in perparation
    /// for such operations.
    ///
    /// This function must be idempotent and cheap to call again with the
    /// same argument.
    fn compute_basis(&self, degree: i32);

    /// Returns the dimension of the algebra in degree `degree`.
    fn dimension(&self, degree: i32) -> usize;

    /// Computes the product `r * s` of two basis elements, and adds the
    /// result to `result`.
    ///
    /// `result` is not required to be aligned.
    fn multiply_basis_elements(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
    );

    /// Computes the product `r * s` of a basis element `r` and a general element `s`, and adds the
    /// result to `result`.
    ///
    /// Neither `result` nor `s` must be aligned.
    fn multiply_basis_element_by_element(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraElementRef<'_>,
    ) {
        let p = self.prime();
        for (s_i, v) in s.terms() {
            self.multiply_basis_elements(result.copy(), (coeff * v) % p, r, s_i);
        }
    }

    /// Computes the product `r * s` of a general element `r` and a basis element `s`, and adds the
    /// result to `result`.
    ///
    /// Neither `result` nor `r` must be aligned.
    fn multiply_element_by_basis_element(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraBasisElement,
    ) {
        let p = self.prime();
        for (r_i, v) in r.terms() {
            self.multiply_basis_elements(result.copy(), (coeff * v) % p, r_i, s);
        }
    }

    /// Computes the product `r * s` of two general elements, and adds the
    /// result to `result`.
    ///
    /// Neither `result`, `s`, nor `r` must be aligned.
    fn multiply_element_by_element(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraElementRef<'_>,
    ) {
        let p = self.prime();
        for (s_i, v) in s.terms() {
            self.multiply_element_by_basis_element(result.copy(), (coeff * v) % p, r, s_i);
        }
    }

    /// Returns a list of filtration-one elements in $Ext(k, k)$.
    ///
    /// These are the same as indecomposable elements of the algebra.
    ///
    /// This function returns a default list of such elements, with their names, for which we want
    /// to compute products with in the resolutions.
    fn default_filtration_one_products(&self) -> Vec<(String, AlgebraBasisElement)> {
        Vec::new()
    }

    /// Converts a basis element into a string for display.
    fn basis_element_to_string(&self, b: AlgebraBasisElement) -> String;

    /// Non-panicking variant of [`Self::basis_element_to_string`]. Returns `None`
    /// when the degree of `b` is negative or its index is out of range for that degree, instead
    /// of panicking. Computes the basis up to `degree` first.
    ///
    /// These are the usual failure conditions. An implementation of
    /// [`Self::basis_element_to_string`] that can fail for other reasons should override both
    /// that method and this one, keeping them consistent.
    fn try_basis_element_to_string(&self, b: AlgebraBasisElement) -> Option<String> {
        if b.degree() < 0 {
            return None;
        }
        self.compute_basis(b.degree());
        if b.idx() >= self.dimension(b.degree()) {
            return None;
        }
        Some(self.basis_element_to_string(b))
    }

    /// Converts a string to a basis element. This must be a one-sided inverse inverse to
    /// both basis_element_to_string and generator_to_string (if [`GeneratedAlgebra`] is
    /// implemented).
    ///
    /// If the input is invalid, the function is allowed to return None or nonsense (since it is
    /// only required to be a one-sided inverse).
    fn basis_element_from_string(&self, elt: &str) -> Option<AlgebraBasisElement>;

    /// Converts a general element into a string for display.
    fn element_to_string(&self, element: AlgebraElementRef<'_>) -> String {
        let result = element
            .terms()
            .map(|(b, value)| {
                let coeff_str = if value == 1 {
                    String::from("")
                } else {
                    format!("{value} * ")
                };
                let b = self.basis_element_to_string(b);
                format!("{coeff_str}{b}")
            })
            .join(" + ");

        if result.is_empty() {
            String::from("0")
        } else {
            result
        }
    }
}

#[enum_dispatch]
pub trait UnstableAlgebra: Algebra {
    fn dimension_unstable(&self, degree: i32, excess: i32) -> usize;

    fn multiply_basis_elements_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        excess: i32,
    );

    /// Computes the product `r * s` of a basis element `r` and a general element `s`, and adds the
    /// result to `result`.
    ///
    /// Neither `result` nor `s` must be aligned.
    fn multiply_basis_element_by_element_unstable(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraElementRef<'_>,
        excess: i32,
    ) {
        let p = self.prime();
        for (s_i, v) in s.terms() {
            self.multiply_basis_elements_unstable(result.copy(), (coeff * v) % p, r, s_i, excess);
        }
    }

    /// Computes the product `r * s` of a general element `r` and a basis element `s`, and adds the
    /// result to `result`.
    ///
    /// Neither `result` nor `r` must be aligned.
    fn multiply_element_by_basis_element_unstable(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraBasisElement,
        excess: i32,
    ) {
        let p = self.prime();
        for (r_i, v) in r.terms() {
            self.multiply_basis_elements_unstable(result.copy(), (coeff * v) % p, r_i, s, excess);
        }
    }

    /// Computes the product `r * s` of two general elements, and adds the
    /// result to `result`.
    ///
    /// Neither `result`, `s`, nor `r` must be aligned.
    fn multiply_element_by_element_unstable(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraElementRef<'_>,
        excess: i32,
    ) {
        let p = self.prime();
        for (s_i, v) in s.terms() {
            self.multiply_element_by_basis_element_unstable(
                result.copy(),
                (coeff * v) % p,
                r,
                s_i,
                excess,
            );
        }
    }
}

/// An algebra that is maybe unstable.
///
/// Every [`Algebra`] implements `MuAlgebra<false>` by ignoring the excess parameter, and every
/// [`UnstableAlgebra`] implements `MuAlgebra<true>`. This makes it possible to write code that is
/// generic over stable and unstable algebras.
pub trait MuAlgebra<const U: bool>: Algebra {
    fn dimension_unstable(&self, degree: i32, excess: i32) -> usize;

    fn multiply_basis_elements_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        excess: i32,
    );

    fn multiply_basis_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraElementRef<'_>,
        excess: i32,
    );

    /// Computes the product `r * s` of a general element `r` and a basis element `s`, and adds the
    /// result to `result`.
    ///
    /// Neither `result` nor `r` must be aligned.
    fn multiply_element_by_basis_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraBasisElement,
        excess: i32,
    );

    /// Computes the product `r * s` of two general elements, and adds the
    /// result to `result`.
    ///
    /// Neither `result`, `s`, nor `r` must be aligned.
    fn multiply_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraElementRef<'_>,
        excess: i32,
    );
}

impl<A: Algebra> MuAlgebra<false> for A {
    fn dimension_unstable(&self, degree: i32, _excess: i32) -> usize {
        self.dimension(degree)
    }

    fn multiply_basis_elements_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        _excess: i32,
    ) {
        self.multiply_basis_elements(result, coeff, r, s)
    }

    fn multiply_basis_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraElementRef<'_>,
        _excess: i32,
    ) {
        self.multiply_basis_element_by_element(result, coeff, r, s)
    }

    fn multiply_element_by_basis_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraBasisElement,
        _excess: i32,
    ) {
        self.multiply_element_by_basis_element(result, coeff, r, s)
    }

    fn multiply_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraElementRef<'_>,
        _excess: i32,
    ) {
        self.multiply_element_by_element(result, coeff, r, s)
    }
}

impl<A: UnstableAlgebra> MuAlgebra<true> for A {
    fn dimension_unstable(&self, degree: i32, excess: i32) -> usize {
        UnstableAlgebra::dimension_unstable(self, degree, excess)
    }

    fn multiply_basis_elements_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraBasisElement,
        excess: i32,
    ) {
        UnstableAlgebra::multiply_basis_elements_unstable(self, result, coeff, r, s, excess)
    }

    fn multiply_basis_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraBasisElement,
        s: AlgebraElementRef<'_>,
        excess: i32,
    ) {
        UnstableAlgebra::multiply_basis_element_by_element_unstable(
            self, result, coeff, r, s, excess,
        )
    }

    fn multiply_element_by_basis_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraBasisElement,
        excess: i32,
    ) {
        UnstableAlgebra::multiply_element_by_basis_element_unstable(
            self, result, coeff, r, s, excess,
        )
    }

    fn multiply_element_by_element_unstable(
        &self,
        result: FpSliceMut,
        coeff: u32,
        r: AlgebraElementRef<'_>,
        s: AlgebraElementRef<'_>,
        excess: i32,
    ) {
        UnstableAlgebra::multiply_element_by_element_unstable(self, result, coeff, r, s, excess)
    }
}

/// An [`Algebra`] equipped with a distinguished presentation.
///
/// These data can be used to specify finite modules as the actions of the distinguished generators.
#[enum_dispatch]
pub trait GeneratedAlgebra: Algebra {
    /// Return generators in `degree`.
    ///
    /// The order of the list is not important.
    ///
    /// This method need not be fast, because they will only be performed when constructing the module,
    /// and will often only involve low dimensional elements.
    fn generators(&self, degree: i32) -> Vec<AlgebraBasisElement>;

    /// Returns the name of a generator.
    ///
    /// By default, this function will forward to [`Algebra::basis_element_to_string()`], but
    /// may be overridden if more concise names are available.
    fn generator_to_string(&self, b: AlgebraBasisElement) -> String {
        self.basis_element_to_string(b)
    }

    /// Decomposes an element into generators.
    ///
    /// Given a basis element $A$, this function returns a list of triples $(c_i, A_i, B_i)$, such
    /// that
    ///
    /// $$ A = \sum_i c_i A_i B_i,$$
    ///
    /// where either ($A_i$ and $B_i$ are basis elements of strictly smaller degree than $A$), or
    /// (one of them is a generator and the other is the identity).
    ///
    /// Combined with actions for generators, this allows us to recursively compute the action
    /// of an element on a module.
    ///
    /// This method need not be fast, because they will only be performed when constructing the module,
    /// and will often only involve low dimensional elements.
    ///
    /// It is invalid to supply an element that is a generator.
    fn decompose_basis_element(
        &self,
        b: AlgebraBasisElement,
    ) -> Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)>;

    /// Returns relations that the algebra wants checked to ensure the consistency of module.
    ///
    /// Relations are encoded as general multi-degree elements which are killed in the quotient:
    /// $$ \sum_i c_i \alpha_i \beta_i = 0. $$
    /// where $c_i$ are coefficients and $\alpha_i$ and $\beta_i$ are basis elements of
    /// arbitrary degree.
    fn generating_relations(
        &self,
        degree: i32,
    ) -> Vec<Vec<(u32, AlgebraBasisElement, AlgebraBasisElement)>>;
}
