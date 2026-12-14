//! Typed basis elements and elements of algebras and modules, so that neither can stand in for the other.

use std::fmt::{self, Display, Formatter};

use fp::{
    prime::ValidPrime,
    vector::{FpCow, FpSlice, FpSliceMut, FpVector},
};
use sseq::coordinates::{Degree, DegreeElement, DegreeGenerator};

/// Defines a basis-element type, a degree with an index, convertible to and from
/// [`DegreeGenerator`].
///
/// The two fields are stored directly rather than as a `DegreeGenerator`, whose degree is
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
            pub fn generator(self) -> DegreeGenerator {
                DegreeGenerator::new(self.degree, self.idx)
            }
        }

        impl From<DegreeGenerator> for $name {
            fn from(g: DegreeGenerator) -> Self {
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

/// Defines an element type: a [`DegreeElement`], a degree with coordinates over the basis of that
/// degree, whose basis elements are `$basis`. The coordinates are owned or borrowed, so callers
/// holding a slice need not copy it; owned elements are `$name<'static>`.
macro_rules! element {
    ($(#[$doc:meta])* $name:ident, $basis:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name<'a>(DegreeElement<'a>);

        impl<'a> $name<'a> {
            /// The element of `degree` with coordinates `vec`: an [`FpVector`] it owns, or an
            /// [`FpSlice`] it borrows.
            #[inline]
            pub fn new(degree: i32, vec: impl Into<FpCow<'a>>) -> Self {
                Self(DegreeElement::new(Degree::from(degree), vec))
            }

            /// The degree.
            #[inline]
            pub fn degree(&self) -> i32 {
                self.0.degree().into()
            }

            /// The coordinates.
            #[inline]
            pub fn vec(&self) -> FpSlice<'_> {
                self.0.vec()
            }

            /// The coordinates, mutably; borrowed coordinates are copied first.
            pub fn vec_mut(&mut self) -> FpSliceMut<'_> {
                self.0.vec_mut()
            }

            /// The coordinates, by value, copied if borrowed.
            pub fn into_vec(self) -> FpVector {
                self.0.into_vec()
            }

            /// This element, borrowing its coordinates.
            #[inline]
            pub fn view(&self) -> $name<'_> {
                $name(self.0.view())
            }

            /// This element with owned coordinates, copied if borrowed.
            #[inline]
            pub fn into_owned(self) -> $name<'static> {
                $name(self.0.into_owned())
            }

            /// The basis elements with nonzero coefficient, with their coefficients.
            #[inline]
            pub fn terms(&self) -> impl Iterator<Item = ($basis, u32)> + '_ {
                let degree = self.degree();
                self.vec()
                    .into_iter_nonzero()
                    .map(move |(i, c)| ($basis::new(degree, i), c))
            }
        }

        impl $name<'static> {
            /// Zero in `degree`, whose basis has `dimension` elements.
            pub fn zero(p: ValidPrime, degree: i32, dimension: usize) -> Self {
                Self::new(degree, FpVector::new(p, dimension))
            }

            /// The basis element `b`, in a degree whose basis has `dimension` elements.
            pub fn basis(p: ValidPrime, b: $basis, dimension: usize) -> Self {
                let mut x = Self::zero(p, b.degree(), dimension);
                x.vec_mut().add_basis_element(b.idx(), 1);
                x
            }
        }

        impl<'a> From<DegreeElement<'a>> for $name<'a> {
            #[inline]
            fn from(x: DegreeElement<'a>) -> Self {
                Self(x)
            }
        }

        impl<'a> From<$name<'a>> for DegreeElement<'a> {
            #[inline]
            fn from(x: $name<'a>) -> Self {
                x.0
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
    AlgebraBasisElement
);

element!(
    /// An element of a module, or of a comodule presented as one.
    ModuleElement,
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

    /// An element round-trips through `DegreeElement`, and lists its terms as basis elements.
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
        let y: DegreeElement = x.clone().into();
        assert_eq!(AlgebraElement::from(y), x);
    }

    /// An element borrowing a row equals the owned one with the same coordinates.
    #[test]
    fn borrowed_element_equals_owned() {
        let row = FpVector::from_slice(TWO, &[1, 0, 1, 1, 0]);
        let borrowed = ModuleElement::new(2, row.slice(1, 4));
        let owned = ModuleElement::new(2, row.slice(1, 4).to_owned());
        assert_eq!(borrowed, owned);
        assert_eq!(borrowed.view(), owned.view());
        assert_eq!(borrowed.into_owned(), owned);
    }
}
