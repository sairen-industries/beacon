//! The daemon's wiring, as a library.
//!
//! Rationale: the factories that turn plugins into scheduled probes used to
//! live in `main.rs`, so tests could only copy them, and deleting the analyst
//! wiring from `main.rs` failed no test (roadmap row 1.5). Here, `main.rs`
//! and the end-to-end tests in `tests/` call the same code.

pub mod backup_cli;
pub mod listen;
pub mod replay_cli;
pub mod wiring;
