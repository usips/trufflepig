//! OS, process, Git, SQLite-deadline, diff, tokenizer-budget, config, and
//! socket/spool transport adapters layered above `tp-kernel`.
//! Contract: `docs/DESIGN.md#workspace-crates`.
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

pub mod background_priority;
pub mod background_process;
pub mod build_identity;
pub mod daemon_transport;
pub mod free_space;
pub mod git_runner;
pub mod line_diff;
pub mod output;
pub mod process_capture;
pub mod query_deadline;
pub mod request_pool;
pub mod runtime_error;
pub mod runtime_paths;
pub mod sqlite_file;
pub mod workspace_config;
