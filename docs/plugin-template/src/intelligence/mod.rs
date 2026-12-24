//! Advisory analysts for this plugin.
//!
//! Rationale: `baseline` is the trivial, model-free analyst that proves the
//! seam works end to end -- inputs, `observe`, signal emission -- before any
//! plugin author reaches for something heavier. See its module doc for the
//! one thing every `Analyst` must never be able to do.

pub mod baseline;
