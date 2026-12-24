//! Metrics this plugin provides.
//!
//! Rationale: one module per metric, as in web-vitals and network. There
//! is one today, `checkin`; a later `/start` run-duration metric would sit
//! beside it.

pub mod checkin;
