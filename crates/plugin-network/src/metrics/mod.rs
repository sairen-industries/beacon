//! Metrics this plugin provides, and the resolution they share.
//!
//! Rationale: one module per metric, as in web-vitals. `resolve` is its
//! own module because every metric here starts from the same step (turn a
//! host into addresses) and must fail it the same way: Down(Dns).

pub mod icmp;
pub mod ping;
pub mod port;
pub mod resolve;
