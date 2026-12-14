//! Pure zero-I/O board domain types: actors, validated identifiers,
//! vocabulary limits, versioned protocol operations/records, and the
//! `BoardBackend` trait.
//! Contract: `docs/board-contract.md`.

#[macro_use]
extern crate tp_kernel;

pub mod board_actor;
pub mod board_collections;
pub mod board_ids;
pub mod board_protocol;
pub mod board_vocabulary;

pub use board_protocol::{
    BOARD_API, BoardBackend, BoardError, BoardOp, BoardReply, BoardRequest, BoardRequestKey,
};
