//! The repository index: the SQLite store and its publication, current
//! source reads, search and ranking, typed results, semantic preparation,
//! and index probes. These modules reference each other and form one crate.
//! Contracts: `docs/index-contract.md`, `docs/retrieval-contract.md`.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout,
    clippy::iter_over_hash_type
)]

#[macro_use]
extern crate tp_kernel;

pub mod index_error;
pub use index_error::IndexError;
pub mod probes;
pub mod results;
pub mod search;
#[cfg(feature = "semantic")]
pub mod semantic_preparation;
pub mod semantic_runtime;
pub mod source;
pub mod store;
#[cfg(feature = "semantic")]
pub mod vector_upkeep;
