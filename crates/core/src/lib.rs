//! BEACON library surface.
//!
//! Rationale: the binary is a thin wiring layer; everything testable lives here
//! so integration tests in `tests/` can drive the real types.

pub mod analyst_host; // Slice 3 Task 7
pub mod api; // Task 4
pub mod build;
pub mod bus; // Task 5
pub mod cause; // Slice 20 Task 8
pub mod checkins; // Heartbeat slice Task 3
pub mod config; // Task 7
pub mod diagnosis; // Slice 20 Task 6
pub mod diagnosis_host; // Slice 20 Task 10
pub mod domain;
pub mod episode; // Slice 3 Task 6
pub mod evidence; // Slice 20 Task 10
pub mod exclusion; // Slice 20 Task 2
pub mod incidents; // Home slice Task 4
pub mod intelligence; // Task 6
pub mod notify; // Task 3
pub mod plugin;
pub mod proxmox_telemetry;
pub mod replay; // Slice 3 Task 12
pub mod reports; // Coverage slice Task 7
pub mod scheduler; // Task 6
pub mod state; // Task 2
pub mod status_board; // Slice 3 Task 9
pub mod store; // Task 3
pub mod supervisor; // Task 2
#[cfg(any(test, feature = "test-util"))]
pub mod testing; // Task 3
