use std::sync::Arc;

use auto_impl::auto_impl;
use fp::{prime::ValidPrime, vector::FpSliceMut};
use itertools::Itertools;

use crate::{
    algebra::Algebra,
    element::{AlgebraBasisElement, AlgebraElementRef, ModuleBasisElement, ModuleElementRef},
};

/// A bounded below module over an algebra.
///
/// To accommodate for infinite modules (e.g. modules in a free resolution), every module is
/// potentially only define up to a degree. The extent to which the module is defined is kept track
/// by two functions:
///
///  - [`Module::max_computed_degree`] gives the maximum degree for which the module is fully
///    defined. It is guaranteed that the module will never change up to this degree in the future.
///
///  - [`Module::compute_basis`] extends the internal data to support querying data up to (and
///    including) a given degree. In general, we can run this beyond the max computed degree.
///
/// A useful example to keep in mind is a [`FreeModule`](crate::module::FreeModule), where we have
/// specified the generators up to some degree `t`. Then `t` is the max computed degree, while
/// `compute_basis` computes data such as the offset of existing generators in potentially higher
/// degrees.
#[auto_impl(Arc, Box)]
pub trait Module: std::fmt::Display + std::any::Any + Send + Sync {
    type Algebra: Algebra;

    /// The algebra the module is over.
    fn algebra(&self) -> Arc<Self::Algebra>;

    /// The minimum degree of the module, which is required to be bounded below
    fn min_degree(&self) -> i32;

    /// Compute internal data of the module so that we can query information up to degree `degree`.
    /// This should be run by the user whenever they want to query such information.
    ///
    /// This function must be idempotent, and defaults to a no-op.
    ///
    /// See [`Module`] documentation for more details.
    #[allow(unused_variables)]
    fn compute_basis(&self, degree: i32) {}

    /// The maximum `t` for which the module is fully defined at `t`. See [`Module`] documentation
    /// for more details.
    fn max_computed_degree(&self) -> i32;

    /// The dimension of a module at the given degree
    fn dimension(&self, degree: i32) -> usize;
    fn act_on_basis(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        x: ModuleBasisElement,
    );

    /// Non-panicking variant of [`Module::act_on_basis`]. Validates the operation and
    /// module degrees/indices and returns an [`ActError`] describing the problem instead of
    /// panicking. On success it delegates to [`Module::act_on_basis`] and returns `Ok(())`.
    fn try_act_on_basis(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        x: ModuleBasisElement,
    ) -> Result<(), ActError> {
        let (op_degree, op_index) = (op.degree(), op.idx());
        let (mod_degree, mod_index) = (x.degree(), x.idx());
        if op_degree < 0 {
            return Err(ActError::IndexOutOfRange(format!(
                "op_degree {op_degree} is negative"
            )));
        }
        self.algebra().compute_basis(op_degree);
        let op_dim = self.algebra().dimension(op_degree);
        if op_index >= op_dim {
            return Err(ActError::IndexOutOfRange(format!(
                "op_index {op_index} out of range for algebra dimension {op_dim} in degree \
                 {op_degree}"
            )));
        }
        let min_degree = self.min_degree();
        if mod_degree < min_degree {
            return Err(ActError::IndexOutOfRange(format!(
                "mod_degree {mod_degree} is below the module's min degree {min_degree}"
            )));
        }
        self.compute_basis(mod_degree);
        let mod_dim = self.dimension(mod_degree);
        if mod_index >= mod_dim {
            return Err(ActError::IndexOutOfRange(format!(
                "mod_index {mod_index} out of range for module dimension {mod_dim} in degree \
                 {mod_degree}"
            )));
        }
        self.act_on_basis(result, coeff, op, x);
        Ok(())
    }

    /// Non-panicking variant of [`Module::act`]. Validates the operation degree/index and
    /// the input degree/length and returns an [`ActError`] describing the problem instead of
    /// panicking. On success it delegates to [`Module::act`] and returns `Ok(())`.
    fn try_act(
        &self,
        result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        input: ModuleElementRef<'_>,
    ) -> Result<(), ActError> {
        let (op_degree, op_index) = (op.degree(), op.idx());
        let input_degree = input.degree();
        if op_degree < 0 {
            return Err(ActError::IndexOutOfRange(format!(
                "op_degree {op_degree} is negative"
            )));
        }
        self.algebra().compute_basis(op_degree);
        let op_dim = self.algebra().dimension(op_degree);
        if op_index >= op_dim {
            return Err(ActError::IndexOutOfRange(format!(
                "op_index {op_index} out of range for algebra dimension {op_dim} in degree \
                 {op_degree}"
            )));
        }
        let min_degree = self.min_degree();
        if input_degree < min_degree {
            return Err(ActError::IndexOutOfRange(format!(
                "input_degree {input_degree} is below the module's min degree {min_degree}"
            )));
        }
        self.compute_basis(input_degree);
        let input_dim = self.dimension(input_degree);
        if input.vec().len() > input_dim {
            return Err(ActError::InvalidInput(format!(
                "input length {} exceeds module dimension {input_dim} in degree {input_degree}",
                input.vec().len()
            )));
        }
        self.act(result, coeff, op, input);
        Ok(())
    }

    /// The name of a basis element. This is useful for debugging and printing results.
    fn basis_element_to_string(&self, x: ModuleBasisElement) -> String;

    /// Whether this is the unit module.
    fn is_unit(&self) -> bool {
        self.min_degree() == 0 && self.max_degree() == Some(0) && self.dimension(0) == 1
    }

    /// The prime the module is over, which should be equal to the prime of the algebra.
    fn prime(&self) -> ValidPrime {
        self.algebra().prime()
    }

    /// `max_degree` is the a degree such that if t > `max_degree`, then `self.dimension(t) = 0`.
    fn max_degree(&self) -> Option<i32> {
        None
    }

    /// Maximum degree of a generator under the Steenrod action. Every element in higher degree
    /// must be obtainable from applying a Steenrod action to a lower degree element.
    fn max_generator_degree(&self) -> Option<i32> {
        self.max_degree()
    }

    fn total_dimension(&self) -> usize {
        let max_degree = self
            .max_degree()
            .expect("total_dimension requires module to be bounded");

        (self.min_degree()..=max_degree)
            .map(|i| self.dimension(i))
            .sum()
    }

    /// The length of `input` need not be equal to the dimension of the module in said degree.
    /// Missing entries are interpreted to be 0, while extra entries must be zero.
    ///
    /// This flexibility is useful when resolving to a stem. The point is that we have elements in
    /// degree `t` that are guaranteed to not contain generators of degree `t`, and we don't know
    /// what generators will be added in degree `t` yet.
    fn act(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        op: AlgebraBasisElement,
        input: ModuleElementRef<'_>,
    ) {
        assert!(input.vec().len() <= self.dimension(input.degree()));
        let p = self.prime();
        for (x, v) in input.terms() {
            self.act_on_basis(result.copy(), (coeff * v) % p, op, x);
        }
    }

    fn act_by_element(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        op: AlgebraElementRef<'_>,
        input: ModuleElementRef<'_>,
    ) {
        assert_eq!(input.vec().len(), self.dimension(input.degree()));
        assert_eq!(op.vec().len(), self.algebra().dimension(op.degree()));
        let p = self.prime();
        for (op_i, v) in op.terms() {
            self.act(result.copy(), (coeff * v) % p, op_i, input);
        }
    }

    fn act_by_element_on_basis(
        &self,
        mut result: FpSliceMut,
        coeff: u32,
        op: AlgebraElementRef<'_>,
        x: ModuleBasisElement,
    ) {
        assert_eq!(op.vec().len(), self.algebra().dimension(op.degree()));
        let p = self.prime();
        for (op_i, v) in op.terms() {
            self.act_on_basis(result.copy(), (coeff * v) % p, op_i, x);
        }
    }

    /// Gives the name of an element. The default implementation is derived from
    /// [`Module::basis_element_to_string`] in the obvious way.
    fn element_to_string(&self, element: ModuleElementRef<'_>) -> String {
        let result = element
            .terms()
            .map(|(x, value)| {
                let coeff = if value == 1 {
                    "".to_string()
                } else {
                    format!("{value} ")
                };
                let basis_elt = self.basis_element_to_string(x);
                format!("{coeff}{basis_elt}")
            })
            .join(" + ");
        if result.is_empty() {
            "0".to_string()
        } else {
            result
        }
    }
}

#[derive(Debug)]
pub struct ModuleFailedRelationError {
    pub relation: String,
    pub value: String,
}

impl std::fmt::Display for ModuleFailedRelationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Relation failed:\n    {}  !=  0\nInstead it is equal to {}\n",
            self.relation, self.value
        )
    }
}

impl std::error::Error for ModuleFailedRelationError {}

/// Error returned by [`Module::try_act`] and [`Module::try_act_on_basis`].
///
/// The variants separate the distinct failure categories so callers (e.g. the
/// Python bindings) can map them to different error types.
#[derive(Debug)]
pub enum ActError {
    /// A degree is negative, or an operation/module index is beyond the dimension in its degree.
    IndexOutOfRange(String),
    /// The input vector is longer than the module dimension in its degree.
    InvalidInput(String),
}

impl std::fmt::Display for ActError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexOutOfRange(m) | Self::InvalidInput(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ActError {}
