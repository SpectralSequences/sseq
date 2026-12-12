//! Traits describing algebras, and implementations thereof for different
//! representations of the Steenrod algebra.

pub mod adem_algebra;
pub use adem_algebra::AdemAlgebra;

mod algebra_trait;
pub use algebra_trait::{Algebra, GeneratedAlgebra, MuAlgebra, UnstableAlgebra};

mod bialgebra_trait;
pub use bialgebra_trait::{Bialgebra, CoproductTerm};
mod hopf;
pub use hopf::{Antipode, FullCoproduct};

pub mod combinatorics;

pub mod field;
pub use field::Field;

pub mod milnor_algebra;
pub use milnor_algebra::{MilnorAlgebra, SteenrodKind};

pub mod motivic;
pub use motivic::MotivicMilnorAlgebra;

mod steenrod_algebra;
pub use steenrod_algebra::{AlgebraSpec, AlgebraType, SteenrodAlgebra};

pub mod pair_algebra;
