//! Durable SQLite board storage, Git commit ingest and review packet
//! assembly, board configuration, project resolution, markup parsing, and
//! runtime database markers.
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

pub mod board_config;
pub mod board_git;
pub mod board_markup;
pub mod board_projects;
pub mod board_runtime_markers;
pub mod board_store_error;
pub mod local_board;

pub use board_config::{BoardConfig, BoardConfigCache};
pub use board_git::{commit_ingest, commit_trailers, repo_identity, review_packet};
pub use board_store_error::BoardStoreError;
pub use local_board::{LocalBoard, SCHEMA_VERSION};
