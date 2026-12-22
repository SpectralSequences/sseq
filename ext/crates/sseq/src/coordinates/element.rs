use std::fmt::{self, Display, Formatter};

use fp::vector::{FpCow, FpSlice, FpSliceMut, FpVector};
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use super::{MultiDegree, MultiDegreeGenerator};

/// An element of a graded vector space. Most commonly used to index elements of spectral
/// sequences.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MultiDegreeElement<'a, const N: usize> {
    /// Degree of the element
    degree: MultiDegree<N>,
    /// Representing vector
    vec: FpCow<'a>,
}

impl<'a, const N: usize> MultiDegreeElement<'a, N> {
    /// The element of `degree` with coordinates `vec`: an [`FpVector`] it owns, or an [`FpSlice`]
    /// it borrows without copying.
    pub fn new(degree: MultiDegree<N>, vec: impl Into<FpCow<'a>>) -> Self {
        Self {
            degree,
            vec: vec.into(),
        }
    }

    /// This element, borrowing its coordinates.
    pub fn view(&self) -> MultiDegreeElement<'_, N> {
        MultiDegreeElement::new(self.degree, self.vec())
    }

    /// This element with owned coordinates, copied if borrowed.
    pub fn into_owned(self) -> MultiDegreeElement<'static, N> {
        MultiDegreeElement::new(self.degree, self.vec.into_owned())
    }

    /// The coordinates, mutably; borrowed coordinates are copied first.
    pub fn vec_mut(&mut self) -> FpSliceMut<'_> {
        self.vec.to_mut()
    }

    pub fn s(&self) -> i32 {
        self.degree.s()
    }

    pub fn t(&self) -> i32 {
        self.degree.t()
    }

    pub fn degree(&self) -> MultiDegree<N> {
        self.degree
    }

    pub fn n(&self) -> i32 {
        self.degree.n()
    }

    pub fn x(&self) -> i32 {
        self.degree.x()
    }

    pub fn y(&self) -> i32 {
        self.degree.y()
    }

    pub fn vec(&self) -> FpSlice<'_> {
        self.vec.as_slice()
    }

    /// The coordinates, by value, copied if borrowed.
    pub fn into_vec(self) -> FpVector {
        self.vec.into_owned()
    }

    /// Get the string representation of the element as a linear combination of generators. For
    /// example, an element in bidegree `(n,s)` with vector `[0,2,1]` will be printed as `2 x_(n, s,
    /// 1) + x_(n, s, 2)`.
    pub fn to_basis_string(&self) -> String {
        self.vec
            .iter_nonzero()
            .map(|(i, v)| {
                let g = MultiDegreeGenerator::new(self.degree(), i);
                let coeff_str = if v != 1 {
                    format!("{v} ")
                } else {
                    String::new()
                };
                format!("{coeff_str}x_{g}")
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

impl<const N: usize> Display for MultiDegreeElement<'_, N> {
    /// ```
    /// # use sseq::coordinates::{MultiDegreeElement, MultiDegree};
    /// # use fp::{prime::P2, vector::FpVector};
    ///
    /// let vec = FpVector::from_slice(P2, &[1, 0, 1]);
    ///
    /// let el3 = MultiDegreeElement::new(MultiDegree::new([1, 2, 3]), vec.clone());
    ///
    /// assert_eq!(format!("{el3}"), String::from("(1, 2, 3, [1, 0, 1])"));
    /// assert_eq!(format!("{el3:#}"), String::from("(1,2,3)[101]"));
    ///
    /// let el0 = MultiDegreeElement::new(MultiDegree::new([]), vec);
    ///
    /// assert_eq!(format!("{el0}"), String::from("([1, 0, 1])"));
    /// assert_eq!(format!("{el0:#}"), String::from("()[101]"));
    /// ```
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let sep = if f.alternate() {
            // Compact representation
            ","
        } else {
            ", "
        };
        let coord_str = self.degree.coords().iter().map(i32::to_string).join(sep);
        if f.alternate() {
            write!(f, "({coord_str})[{:#}]", self.vec())
        } else if N == 0 {
            write!(f, "({})", self.vec())
        } else {
            write!(f, "({coord_str}, {})", self.vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use fp::{prime::ValidPrime, vector::FpVector};

    use super::*;

    /// An element borrowing a row equals the owned element with the same coordinates, and writing
    /// to it copies the row instead of touching the source.
    #[test]
    fn borrowed_element_copies_on_write() {
        let p = ValidPrime::new(2);
        let degree = MultiDegree::<2>::n_s(3, 1);
        let source = FpVector::from_slice(p, &[0, 1, 1, 0, 1, 0, 1]);

        let mut borrowed = MultiDegreeElement::new(degree, source.slice(2, 6));
        let owned = MultiDegreeElement::new(degree, source.slice(2, 6).to_owned());
        assert_eq!(borrowed, owned);
        assert_eq!(borrowed.to_string(), owned.to_string());

        borrowed.vec_mut().set_entry(0, 0);
        assert_eq!(borrowed.vec().entry(0), 0);
        assert_eq!(source.entry(2), 1);
        assert_eq!(
            borrowed.into_owned().into_vec(),
            FpVector::from_slice(p, &[0, 0, 1, 0])
        );
    }

    /// The single-grading aliases: degrees convert from `i32` and order by degree, generators by
    /// degree then index, and an element can borrow its coordinates.
    #[test]
    fn single_grading_aliases() {
        use crate::coordinates::{Degree, DegreeElement, DegreeGenerator};

        let p = ValidPrime::new(3);
        assert_eq!(i32::from(Degree::from(7)), 7);
        assert!(Degree::from(2) < Degree::from(5));
        assert!(DegreeGenerator::new(2, 9) < DegreeGenerator::new(3, 0));
        assert!(DegreeGenerator::new(3, 0) < DegreeGenerator::new(3, 1));

        let v = FpVector::from_slice(p, &[0, 2, 1]);
        let x = DegreeElement::new(Degree::from(4), v.slice(1, 3));
        assert_eq!(x.t(), 4);
        assert_eq!(x.into_owned().into_vec(), FpVector::from_slice(p, &[2, 1]));
    }
}
