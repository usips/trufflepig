//! Pure zero-I/O primitives shared by every trufflepig crate: typed error
//! codes, validated identities and spans, output format types, percent path
//! encoding, and request context.
//! Contract: `docs/DESIGN.md#workspace-crates`.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout
)]

// First, so `coded!` is in textual scope for every later module.
#[macro_use]
pub mod coded_error;
pub mod identity;
pub mod kernel_error;
pub mod output_format;
pub mod path_codec;
pub mod request_context;
pub mod short_text;
