//! Durable SQLite board storage, Git commit ingest and review packet
//! assembly, board configuration, project resolution, markup parsing, and
//! runtime database markers.
//! Contract: `docs/board-contract.md`.

#[macro_use]
extern crate tp_kernel;

pub mod board_config;
pub mod board_git;
pub mod board_markup;
pub mod board_projects;
pub mod board_runtime_markers;
pub mod local_board;

pub use board_config::{BoardConfig, BoardConfigCache};
pub use board_git::{commit_ingest, commit_trailers, repo_identity, review_packet};
pub use local_board::{LocalBoard, SCHEMA_VERSION};
