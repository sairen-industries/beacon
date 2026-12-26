//! A read-only Proxmox source: a guest's tasks as change events, its status
//! as a fact.
//!
//! Rationale: Proxmox records who asked a guest to stop, shut down, reboot,
//! migrate or start, and when, and keeps that history. Reading it at
//! diagnosis time, back to the guest's last start rather than over a fixed
//! window, works for a Down BEACON never saw begin (a guest already off
//! when BEACON started). Only tasks that ended OK count: a failed stop
//! stopped nothing. The status says whether the guest is off now and, from
//! its uptime, when its current boot began, which catches restarts that
//! leave no start task. This source never writes: the token it is given is
//! meant to hold `PVEAuditor` only, and it makes nothing but GET requests.
//!
//! The token is a secret. It comes from `BEACON_PROXMOX_TOKEN` only, its
//! `Debug` prints `<redacted>`, and no error or event is built from it.

mod api;
pub mod config;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::diagnosis::{ChangeAction, ChangeEvent, Fact, GuestKind, ScopeItem};
use beacon_core::evidence::{ChangeSource, FactSource, SourceContext, SourceError};
use beacon_core::proxmox_telemetry::{ProxmoxSnapshot, ProxmoxTelemetry};
use chrono::{DateTime, TimeDelta, Utc};

use crate::api::{Api, TaskRow};
pub use crate::config::{ProxmoxConfig, DEFAULT_TIMEOUT};

/// The id this source's events and evidence lines carry.
pub const SOURCE_ID: &str = "proxmox";

/// A Proxmox API token, `user@realm!tokenid=secret`.
pub struct ProxmoxToken(String);

impl ProxmoxToken {
    /// A token from `user@realm!tokenid=secret`, surrounding whitespace
    /// ignored. The error never repeats what it was given.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let shape = || "the Proxmox token is not user@realm!tokenid=secret".to_string();
        let (id, secret) = s.split_once('=').ok_or_else(shape)?;
        let (user, token_id) = id.split_once('!').ok_or_else(shape)?;
        let (name, realm) = user.split_once('@').ok_or_else(shape)?;
        if [secret, token_id, name, realm].iter().any(|p| p.is_empty()) {
            return Err(shape());
        }
        Ok(Self(s.to_string()))
    }

    /// The whole token, for the `Authorization` header only.
    fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ProxmoxToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProxmoxToken(<redacted>)")
    }
}

/// How long one telemetry reading is shared across metrics.
const TELEMETRY_TTL: Duration = Duration::from_secs(10);

/// One cached telemetry reading and when it was fetched.
#[derive(Debug, Clone)]
struct CachedSnapshot {
    fetched_at: Instant,
    snapshot: ProxmoxSnapshot,
}

/// Reads one Proxmox's guests.
pub struct ProxmoxSource {
    config: ProxmoxConfig,
    api: Api,
    /// Per guest/node slot so concurrent metric probes share one GET.
    telemetry_cache: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<CachedSnapshot>>>>>,
}

impl fmt::Debug for ProxmoxSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxmoxSource")
            .field("config", &self.config)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl ProxmoxSource {
    /// A source for `config`, authenticating with `token`. Err when the
    /// `ca_file` cannot be read or holds no certificate, so a broken CA
    /// never falls back to trusting the system's.
    pub fn new(config: ProxmoxConfig, token: ProxmoxToken) -> Result<Self, String> {
        let api = Api::new(&config, &token)?;
        Ok(Self {
            config,
            api,
            telemetry_cache: Mutex::new(HashMap::new()),
        })
    }

    /// One telemetry reading per key, shared for `TELEMETRY_TTL`.
    async fn cached_snapshot(
        &self,
        key: String,
        fetch: impl std::future::Future<Output = Result<ProxmoxSnapshot, SourceError>>,
    ) -> Result<ProxmoxSnapshot, String> {
        let slot = {
            let mut cache = self
                .telemetry_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                cache
                    .entry(key)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
            )
        };
        let mut guard = slot.lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.fetched_at.elapsed() < TELEMETRY_TTL {
                return Ok(cached.snapshot.clone());
            }
        }
        let snapshot = fetch.await.map_err(|e| e.0)?;
        *guard = Some(CachedSnapshot {
            fetched_at: Instant::now(),
            snapshot: snapshot.clone(),
        });
        Ok(snapshot)
    }

    /// Every OK start/stop/shutdown/reboot/migrate task in the guest's
    /// history, oldest first, read by `deadline`.
    async fn events(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        scope: &str,
        deadline: Instant,
    ) -> Result<Vec<ChangeEvent>, SourceError> {
        let label = label(kind, vmid);
        let what = format!("the task list of {label} on {node}");
        let rows = self.api.tasks(node, vmid, &what, deadline).await?;
        let mut events: Vec<ChangeEvent> = rows
            .iter()
            .filter_map(|row| event(row, vmid, &label, scope))
            .collect();
        events.sort_by_key(|e| e.at);
        Ok(events)
    }
}

/// The guest a scope item names, if it is one.
fn guest(scope: &ScopeItem) -> Option<(&str, GuestKind, u32)> {
    match scope {
        ScopeItem::Guest { node, kind, vmid } => Some((node.as_str(), *kind, *vmid)),
        _ => None,
    }
}

fn not_a_guest(scope: &ScopeItem) -> SourceError {
    SourceError(format!("{} is not a Proxmox guest", scope.key()))
}

/// "CT 105" or "VM 100", as Proxmox's own UI names them.
fn label(kind: GuestKind, vmid: u32) -> String {
    match kind {
        GuestKind::Ct => format!("CT {vmid}"),
        GuestKind::Vm => format!("VM {vmid}"),
    }
}

/// What a task type asked for, and how a sentence says it. `None` for every
/// type that neither starts nor stops a guest (backups, consoles,
/// snapshots...).
fn action_of(kind: &str) -> Option<(ChangeAction, &'static str)> {
    Some(match kind {
        "vzstart" | "qmstart" => (ChangeAction::Start, "started"),
        "vzshutdown" | "qmshutdown" => (ChangeAction::Shutdown, "shut down"),
        "vzstop" | "qmstop" => (ChangeAction::Stop, "stopped"),
        "vzreboot" | "qmreboot" => (ChangeAction::Reboot, "rebooted"),
        "vzmigrate" | "qmigrate" => (ChangeAction::Migrate, "migrated"),
        _ => return None,
    })
}

/// The change event one task row is, when it is a counted type that ended
/// OK, about this guest.
fn event(row: &TaskRow, vmid: u32, label: &str, scope: &str) -> Option<ChangeEvent> {
    let (action, verb) = action_of(&row.kind)?;
    if row.status.as_deref() != Some("OK") {
        return None;
    }
    if row.id.as_deref().is_some_and(|id| id != vmid.to_string()) {
        return None;
    }
    let at = DateTime::from_timestamp(row.endtime?, 0)?;
    let actor = row.user.clone().filter(|u| !u.is_empty());
    let summary = match &actor {
        Some(user) => format!("{label} {verb} by {user}"),
        None => format!("{label} {verb}"),
    };
    Some(ChangeEvent {
        at,
        source: SOURCE_ID.to_string(),
        action,
        actor,
        summary,
        link: row.upid.clone(),
        scope: scope.to_string(),
    })
}

/// The end of the latest start task in `events`.
fn last_start_task(events: &[ChangeEvent]) -> Option<DateTime<Utc>> {
    events
        .iter()
        .filter(|e| e.action == ChangeAction::Start)
        .map(|e| e.at)
        .max()
}

#[async_trait]
impl ProxmoxTelemetry for ProxmoxSource {
    async fn read_guest(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<ProxmoxSnapshot, String> {
        let key = format!("guest:{node}:{}:{vmid}", kind.tag());
        self.cached_snapshot(key, async {
            let began = Instant::now();
            let label = label(kind, vmid);
            let what = format!("the status of {label} on {node}");
            let deadline = self.api.deadline();
            let status = self.api.status(node, kind, vmid, &what, deadline).await?;
            let running = status.status == "running";
            let cpu_pct = status
                .cpu
                .filter(|c| c.is_finite())
                .map(|c| (c * 100.0).clamp(0.0, 100.0));
            let mut disk_total_bytes = status.maxdisk.filter(|&d| d > 0);
            let mut disk_used_bytes = disk_total_bytes.and(status.disk);
            let mut mem_used_bytes = status.mem;
            let mut mem_total_bytes = status.maxmem;
            let mut mem_unavailable = None;
            let mut disk_unavailable = None;
            if kind == GuestKind::Vm && running {
                if status.maxdisk.unwrap_or(0) == 0 || status.disk.unwrap_or(0) == 0 {
                    disk_used_bytes = None;
                    disk_total_bytes = None;
                    disk_unavailable = Some(
                        "proxmox does not report filesystem usage for QEMU VMs; install node_exporter for disk metrics"
                            .to_string(),
                    );
                }
                if let (Some(free), Some(total)) = (status.freemem, status.maxmem) {
                    if total > 0 {
                        mem_used_bytes = Some(total.saturating_sub(free.min(total)));
                        mem_total_bytes = Some(total);
                    }
                } else if status.balloon.unwrap_or(0) == 0
                    || status
                        .mem
                        .zip(status.maxmem)
                        .is_some_and(|(m, max)| max > 0 && m >= max)
                {
                    mem_used_bytes = None;
                    mem_total_bytes = status.maxmem;
                    mem_unavailable = Some(
                        "proxmox does not report guest memory usage for QEMU VMs without ballooning/guest memory stats; install node_exporter for RAM metrics"
                            .to_string(),
                    );
                } else {
                    mem_used_bytes = status.mem;
                    mem_total_bytes = status.maxmem;
                }
            }
            Ok(ProxmoxSnapshot {
                at: Utc::now(),
                took: began.elapsed(),
                running,
                cpu_pct,
                mem_used_bytes,
                mem_total_bytes,
                disk_used_bytes,
                disk_total_bytes,
                mem_unavailable,
                disk_unavailable,
                label,
            })
        })
        .await
    }

    async fn read_node(&self, node: &str) -> Result<ProxmoxSnapshot, String> {
        let key = format!("node:{node}");
        self.cached_snapshot(key, async {
            let began = Instant::now();
            let what = format!("the status of node {node}");
            let deadline = self.api.deadline();
            let status = self.api.node_status(node, &what, deadline).await?;
            let cpu_pct = status
                .cpu
                .filter(|c| c.is_finite())
                .map(|c| (c * 100.0).clamp(0.0, 100.0));
            Ok(ProxmoxSnapshot {
                at: Utc::now(),
                took: began.elapsed(),
                running: true,
                cpu_pct,
                mem_used_bytes: status.memory.as_ref().map(|m| m.used),
                mem_total_bytes: status.memory.as_ref().map(|m| m.total),
                disk_used_bytes: status.rootfs.as_ref().map(|r| r.used),
                disk_total_bytes: status.rootfs.as_ref().map(|r| r.total),
                mem_unavailable: None,
                disk_unavailable: None,
                label: node.to_string(),
            })
        })
        .await
    }
}

#[async_trait]
impl ChangeSource for ProxmoxSource {
    fn id(&self) -> &str {
        SOURCE_ID
    }

    fn covers(&self, scope: &ScopeItem) -> bool {
        guest(scope).is_some()
    }

    /// Back to and including the guest's most recent start task, and at
    /// least back to `since`. With no start in the history, all of it.
    async fn change_events(
        &self,
        scope: &ScopeItem,
        _ctx: &SourceContext<'_>,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeEvent>, SourceError> {
        let (node, kind, vmid) = guest(scope).ok_or_else(|| not_a_guest(scope))?;
        let deadline = self.api.deadline();
        let mut events = self
            .events(node, kind, vmid, &scope.key(), deadline)
            .await?;
        if let Some(start) = last_start_task(&events) {
            let from = start.min(since);
            events.retain(|e| e.at >= from);
        }
        Ok(events)
    }
}

#[async_trait]
impl FactSource for ProxmoxSource {
    fn id(&self) -> &str {
        SOURCE_ID
    }

    fn covers(&self, scope: &ScopeItem) -> bool {
        guest(scope).is_some()
    }

    /// Whether the guest runs now, and when its current boot began: now
    /// minus its uptime when running, otherwise its latest start task's
    /// end, or `None` when the history holds no start. The status and
    /// task-list reads share one timeout.
    async fn facts(
        &self,
        scope: &ScopeItem,
        ctx: &SourceContext<'_>,
    ) -> Result<Vec<Fact>, SourceError> {
        let (node, kind, vmid) = guest(scope).ok_or_else(|| not_a_guest(scope))?;
        let key = scope.key();
        let what = format!("the status of {} on {node}", label(kind, vmid));
        let deadline = self.api.deadline();
        let status = self.api.status(node, kind, vmid, &what, deadline).await?;
        let running = status.status == "running";
        let booted = status
            .uptime
            .filter(|&up| running && up > 0)
            .and_then(|up| TimeDelta::try_seconds(i64::try_from(up).ok()?))
            .and_then(|up| ctx.now.checked_sub_signed(up));
        let last_start = match booted {
            Some(at) => Some(at),
            None => last_start_task(&self.events(node, kind, vmid, &key, deadline).await?),
        };
        Ok(vec![Fact::Guest {
            scope: key,
            running,
            last_start,
        }])
    }
}
