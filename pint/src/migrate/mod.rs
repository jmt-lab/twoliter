//! Converting a project to schema-version 3 (docs/pint/07, "`pint migrate`"): the writer of a
//! v3 project from a model, and the in-place migration built on it.

pub mod inplace;
pub mod write;

pub use inplace::{Error, Only, Op, Options, Plan, migrate};
pub use write::write_v3;
