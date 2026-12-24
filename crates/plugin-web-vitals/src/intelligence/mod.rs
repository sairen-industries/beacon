//! Advisory analysts for this plugin.
//!
//! Rationale: `baseline` needs no training data and no model file — it is
//! the seam-proving analyst. Other analysts can be added to this module
//! without redesigning it.

pub mod baseline;
pub mod floor;
