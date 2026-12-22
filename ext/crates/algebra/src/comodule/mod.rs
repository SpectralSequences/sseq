//! Comodules over the duals of algebras, presented as modules whose operations lower degree.

mod check;
mod comodule_trait;
mod finite_comodule;

pub use check::check_associativity;
pub use comodule_trait::Comodule;
pub use finite_comodule::FiniteComodule;
