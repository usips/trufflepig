//! The trufflepig application layer: CLI, daemons, the system router,
//! workspaces, and diagnostics over the library crates in `crates/`.
//! Crate map: `docs/DESIGN.md#workspace-crates`.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout
)]

#[macro_use]
extern crate tp_kernel;

pub(crate) mod cli;
pub(crate) mod cli_errors;
pub(crate) mod daemon;
pub(crate) mod diagnostics;
pub(crate) mod system;
pub(crate) mod workspace;

// The library surface: the binary entry point.
pub use cli::emission::execute;
