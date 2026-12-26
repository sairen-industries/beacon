//! IO-free seam for reading live Proxmox node and guest telemetry.
//!
//! Rationale: the host plugin needs CPU, memory and disk figures for targets
//! linked to a Proxmox guest or node without depending on the Proxmox source
//! crate. Core defines this small trait and snapshot shape; the Proxmox source
//! implements it, and wiring hands one shared implementation to both the cause
//! verifier and the host plugin.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::diagnosis::GuestKind;

/// One live reading of a Proxmox guest or node.
#[derive(Debug, Clone)]
pub struct ProxmoxSnapshot {
    /// When Proxmox answered.
    pub at: DateTime<Utc>,
    /// How long the read took.
    pub took: Duration,
    /// False for a stopped guest; true for a running guest or an answering node.
    pub running: bool,
    /// CPU usage percentage, clamped to 0–100.
    pub cpu_pct: Option<f64>,
    /// Memory in use, in bytes.
    pub mem_used_bytes: Option<u64>,
    /// Total memory, in bytes.
    pub mem_total_bytes: Option<u64>,
    /// Disk in use, in bytes.
    pub disk_used_bytes: Option<u64>,
    /// Total disk size, in bytes.
    pub disk_total_bytes: Option<u64>,
    /// Set when Proxmox cannot honestly report guest memory usage (e.g. a QEMU VM
    /// with ballooning disabled and no `freemem`), so `memory` emits `Skipped`
    /// instead of `Unmeasured` or a false 100% Degraded warning.
    pub mem_unavailable: Option<String>,
    /// Set when Proxmox cannot honestly report guest filesystem usage (e.g. a QEMU
    /// VM where `/status/current` reports `disk = 0`), so `disk_space` emits `Skipped`.
    pub disk_unavailable: Option<String>,
    /// Human-readable label ("CT 105", "VM 100", or the node name).
    pub label: String,
}

/// Reads live telemetry from Proxmox for guests and nodes.
#[async_trait]
pub trait ProxmoxTelemetry: Send + Sync + std::fmt::Debug {
    /// Read a guest's current status.
    async fn read_guest(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<ProxmoxSnapshot, String>;

    /// Read a node's current status.
    async fn read_node(&self, node: &str) -> Result<ProxmoxSnapshot, String>;
}
