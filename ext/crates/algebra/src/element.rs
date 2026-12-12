//! Typed basis elements and elements of algebras and modules, so that neither can stand in for the other.

use std::fmt::{self, Display, Formatter};

use fp::{
    prime::ValidPrime,
    vector::{FpSlice, FpSliceMut, FpVector},
};
use sseq::coordinates::{MultiDegree, MultiDegreeElement, MultiDegreeGenerator};

/// Defines a basis-element type, a degree with an index, convertible to and from
/// [`MultiDegreeGenerator<1>`].
///
/// The two fields are stored directly rather than as a `MultiDegreeGenerator<1>`, whose degree is
/// an array: a struct holding an array is passed through memory, while this one is passed in two
/// registers, as the loose pair it replaces was. Fields in this order make the derived order the
/// one by degree, then index.
macro_rules! basis_element {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name {
            degree: i32,
            idx: usize,
        }

        impl $name {
            /// The basis element of index `idx` in `degree`.
            pub fn new(degree: i32, idx: usize) -> Self {
                Self { degree, idx }
            }

            /// The degree.
            pub fn degree(self) -> i32 {
                self.degree
            }

            /// The index in the basis of its degree.
            pub fn idx(self) -> usize {
                self.idx
            }

            /// The untyped degree and index.
            pub fn generator(self) -> MultiDegreeGenerator<1> {
                MultiDegreeGenerator::new(self.degree, self.idx)
            }
        }

        impl From<MultiDegreeGenerator<1>> for $name {
            fn from(g: MultiDegreeGenerator<1>) -> Self {
                Self::new(g.t(), g.idx())
            }
        }

        impl Display for $name {
            fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
                write!(f, "({}, {})", self.degree(), self.idx())
            }
        }
    };
}

/// Defines an element type, a degree with coordinates over the basis of that degree, whose basis
/// elements are `$basis`. The coordinates are owned (`FpVector`, the default) or borrowed
/// (`FpSlice`, through the `$ref` alias), so callers holding a slice need not copy it.
macro_rules! element {
    ($(#[$doc:meta])* $name:ident, $(#[$ref_doc:meta])* $ref:ident, $basis:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name<V = FpVector> {
            degree: i32,
            vec: V,
        }

        $(#[$ref_doc])*
        pub type $ref<'a> = $name<FpSlice<'a>>;

        impl<V> $name<V> {
            /// The element of `degree` with coordinates `vec`.
            pub fn new(degree: i32, vec: V) -> Self {
                Self { degree, vec }
            }

            /// The degree.
            pub fn degree(&self) -> i32 {
                self.degree
            }
        }

        impl $name {
            /// Zero in `degree`, whose basis has `dimension` elements.
            pub fn zero(p: ValidPrime, degree: i32, dimension: usize) -> Self {
                Self::new(degree, FpVector::new(p, dimension))
            }

            /// The basis element `b`, in a degree whose basis has `dimension` elements.
            pub fn basis(p: ValidPrime, b: $basis, dimension: usize) -> Self {
                let mut x = Self::zero(p, b.degree(), dimension);
                x.vec.add_basis_element(b.idx(), 1);
                x
            }

            /// The coordinates.
            pub fn vec(&self) -> FpSlice<'_> {
                self.vec.as_slice()
            }

            /// The coordinates, mutably.
            pub fn vec_mut(&mut self) -> FpSliceMut<'_> {
                self.vec.as_slice_mut()
            }

            /// The coordinates, by value.
            pub fn into_vec(self) -> FpVector {
                self.vec
            }

            /// A borrowed view.
            pub fn view(&self) -> $ref<'_> {
                $name::new(self.degree, self.vec.as_slice())
            }

            /// The basis elements with nonzero coefficient, with their coefficients.
            pub fn terms(&self) -> impl Iterator<Item = ($basis, u32)> + '_ {
                self.view().terms()
            }
        }

        impl<'a> $name<FpSlice<'a>> {
            /// The coordinates.
            pub fn vec(self) -> FpSlice<'a> {
                self.vec
            }

            /// The basis elements with nonzero coefficient, with their coefficients.
            pub fn terms(self) -> impl Iterator<Item = ($basis, u32)> + 'a {
                let degree = self.degree;
                self.vec
                    .iter_nonzero()
                    .map(move |(i, c)| ($basis::new(degree, i), c))
            }

            /// An owned copy.
            pub fn to_owned(self) -> $name {
                $name::new(self.degree, self.vec.to_owned())
            }
        }

        impl From<MultiDegreeElement<1>> for $name {
            fn from(x: MultiDegreeElement<1>) -> Self {
                Self::new(x.t(), x.into_vec())
            }
        }

        impl From<$name> for MultiDegreeElement<1> {
            fn from(x: $name) -> Self {
                MultiDegreeElement::new(MultiDegree::new([x.degree]), x.vec)
            }
        }
    };
}

basis_element!(
    /// A basis element of an algebra, such as an operation acting on a module.
    AlgebraBasisElement
);

basis_element!(
    /// A basis element of a module, or of a comodule presented as one.
    ModuleBasisElement
);

element!(
    /// An element of an algebra.
    AlgebraElement,
    /// An element of an algebra with borrowed coordinates.
    AlgebraElementRef,
    AlgebraBasisElement
);

element!(
    /// An element of a module, or of a comodule presented as one.
    ModuleElement,
    /// An element of a module with borrowed coordinates.
    ModuleElementRef,
    ModuleBasisElement
);

#[cfg(test)]
mod tests {
    use fp::prime::TWO;

    use super::*;

    /// Basis elements are ordered by degree, then by index.
    #[test]
    fn basis_elements_order_by_degree_then_index() {
        let b = ModuleBasisElement::new;
        let mut v = vec![b(2, 0), b(1, 5), b(-1, 3), b(1, 2)];
        v.sort();
        assert_eq!(v, [b(-1, 3), b(1, 2), b(1, 5), b(2, 0)]);
    }

    /// An element round-trips through `MultiDegreeElement`, and lists its terms as basis elements.
    #[test]
    fn element_terms_and_round_trip() {
        let mut x = AlgebraElement::basis(TWO, AlgebraBasisElement::new(3, 1), 4);
        x.vec_mut().add_basis_element(3, 1);
        let terms: Vec<_> = x.terms().collect();
        assert_eq!(
            terms,
            [
                (AlgebraBasisElement::new(3, 1), 1),
                (AlgebraBasisElement::new(3, 3), 1)
            ]
        );
        let y: MultiDegreeElement<1> = x.clone().into();
        assert_eq!(AlgebraElement::from(y), x);
    }
}
