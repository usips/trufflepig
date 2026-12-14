//! Pure zero-I/O board domain types: actors, validated identifiers,
//! vocabulary limits, versioned protocol operations/records, and the
//! `BoardBackend` trait.
//! Contract: `docs/board-contract.md`.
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

pub mod board_actor;
pub mod board_collections;
pub mod board_domain_error;
pub mod board_ids;
pub mod board_protocol;
pub mod board_vocabulary;

pub use board_domain_error::BoardDomainError;
pub use board_protocol::{
    BOARD_API, BoardBackend, BoardError, BoardOp, BoardReply, BoardRequest, BoardRequestKey,
};
