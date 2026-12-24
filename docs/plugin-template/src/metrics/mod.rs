//! Metrics this plugin provides.
//!
//! Rationale: one module per metric, grouped here so `Plugin::metrics()` has
//! one place to import from. Add a new metric by adding a module and a line
//! to `Plugin::metrics()` in `src/lib.rs`, not by growing this file.

pub mod example;
