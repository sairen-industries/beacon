//! The vocabulary of the cause verifier: what stands behind a target, what
//! changed around it, what is true of it now, and what an incident's cause
//! was found to be.
//!
//! Rationale: an availability Down says that a target stopped answering, not
//! why. The diagnosis seam gathers evidence from change sources (did someone
//! ask for this?) and fact sources (how did it end?), and a diagnoser turns
//! that evidence into a cause. These types are that seam's shared language,
//! kept in one module with no IO so that the store, the sources, the rules
//! and the host all speak it without knowing about each other.
//!
//! A target's scope is what the operator says stands behind it (a Proxmox
//! guest, systemd units, Docker containers). BEACON never infers it. Each
//! scope item has a stable string key, which is how change events and facts
//! name what they are about and how the store finds them again.

use chrono::{DateTime, Utc};

use crate::domain::{TargetId, TargetKey};
use crate::store::Silence;

/// Whether a Proxmox guest is a container or a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestKind {
    /// An LXC container (`ct` in a scope string).
    Ct,
    /// A QEMU virtual machine (`vm` in a scope string).
    Vm,
}

impl GuestKind {
    /// "ct" or "vm".
    pub fn tag(self) -> &'static str {
        match self {
            GuestKind::Ct => "ct",
            GuestKind::Vm => "vm",
        }
    }
}

/// One thing that stands behind a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeItem {
    /// A Proxmox guest on `node`.
    Guest {
        node: String,
        kind: GuestKind,
        vmid: u32,
    },
    /// A Proxmox hypervisor node.
    Node { node: String },
    /// A systemd unit on the host whose exporter is target `exporter`.
    Unit { exporter: TargetId, name: String },
    /// A Docker container on the host whose exporter is target `exporter`.
    Container { exporter: TargetId, name: String },
}

impl ScopeItem {
    /// The stable key change events and facts are stored under:
    /// "proxmox:pve1/ct/101", "systemd:<exporter>/<unit>",
    /// "docker:<exporter>/<name>".
    pub fn key(&self) -> String {
        match self {
            ScopeItem::Guest { node, kind, vmid } => {
                format!("proxmox:{node}/{}/{vmid}", kind.tag())
            }
            ScopeItem::Node { node } => format!("proxmox:node/{node}"),
            ScopeItem::Unit { exporter, name } => format!("systemd:{}/{name}", exporter.0),
            ScopeItem::Container { exporter, name } => format!("docker:{}/{name}", exporter.0),
        }
    }

    /// A guest from its config string, `<node>/<ct|vm>/<vmid>` (for example
    /// "pve1/ct/101"). Err says what is wrong.
    pub fn parse_guest(raw: &str) -> Result<Self, String> {
        let shape = || format!("guest {raw:?} is not <node>/<ct|vm>/<vmid>, as in \"pve1/ct/101\"");
        let parts: Vec<&str> = raw.split('/').collect();
        let [node, kind, vmid] = parts.as_slice() else {
            return Err(shape());
        };
        if node.is_empty() {
            return Err(shape());
        }
        let kind = match *kind {
            "ct" => GuestKind::Ct,
            "vm" => GuestKind::Vm,
            _ => return Err(shape()),
        };
        let vmid = vmid.parse::<u32>().map_err(|_| shape())?;
        Ok(ScopeItem::Guest {
            node: (*node).to_string(),
            kind,
            vmid,
        })
    }

    /// A Proxmox node from its name, such as "pve1". Err says what is wrong.
    pub fn parse_node(raw: &str) -> Result<Self, String> {
        if raw.is_empty() || raw.contains('/') {
            return Err(format!(
                "node {raw:?} is not a Proxmox node name without '/'"
            ));
        }
        Ok(ScopeItem::Node {
            node: raw.to_string(),
        })
    }
}

/// Everything the operator says stands behind one target. Empty for a
/// target with no `[target.scope]`, whose incidents are always `unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scope {
    pub items: Vec<ScopeItem>,
}

impl Scope {
    /// Each item's key, in item order.
    pub fn keys(&self) -> Vec<String> {
        self.items.iter().map(ScopeItem::key).collect()
    }

    /// True when the target names nothing behind it.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// What a change event asked for.
///
/// Its own field, beyond the roadmap's six, so that the rules never parse a
/// summary (plan deviation 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeAction {
    Start,
    Stop,
    Shutdown,
    Reboot,
    Migrate,
    /// A kill request with the signal it sent ("TERM", "KILL", "HUP"...).
    Kill {
        signal: String,
    },
}

impl ChangeAction {
    /// The stored tag: "start", "stop", "shutdown", "reboot", "migrate", or
    /// "kill:<signal>" (for example "kill:TERM").
    pub fn tag(&self) -> String {
        match self {
            ChangeAction::Start => "start".into(),
            ChangeAction::Stop => "stop".into(),
            ChangeAction::Shutdown => "shutdown".into(),
            ChangeAction::Reboot => "reboot".into(),
            ChangeAction::Migrate => "migrate".into(),
            ChangeAction::Kill { signal } => format!("kill:{signal}"),
        }
    }

    /// The action a stored tag names, `None` for anything `tag` never
    /// writes. Every action reads back from its own tag.
    pub fn from_tag(s: &str) -> Option<Self> {
        match s {
            "start" => Some(ChangeAction::Start),
            "stop" => Some(ChangeAction::Stop),
            "shutdown" => Some(ChangeAction::Shutdown),
            "reboot" => Some(ChangeAction::Reboot),
            "migrate" => Some(ChangeAction::Migrate),
            // An empty signal is kept, not refused: `tag` writes "kill:" for
            // a kill whose signal the source did not give, and a stored tag
            // this refuses would make the whole read Corrupt.
            other => other
                .strip_prefix("kill:")
                .map(|signal| ChangeAction::Kill {
                    signal: signal.to_string(),
                }),
        }
    }
}

/// One change a source saw around a scope item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvent {
    /// When it happened. Stored in whole seconds.
    pub at: DateTime<Utc>,
    /// Which source saw it ("proxmox", "docker").
    pub source: String,
    /// What was asked for.
    pub action: ChangeAction,
    /// Who asked, when the source knows (`root@pam`).
    pub actor: Option<String>,
    /// One line for a person to read.
    pub summary: String,
    /// The source's own id for it (a Proxmox UPID). With `source`, what
    /// makes the event unique: the same task read twice is stored once.
    pub link: String,
    /// The `ScopeItem::key` it is about.
    pub scope: String,
}

/// A change event as stored, with its row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChangeEvent {
    pub id: i64,
    pub event: ChangeEvent,
}

/// What a fact source read about a scope item at diagnosis time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact {
    /// A Proxmox guest's status and its current boot.
    Guest {
        scope: String,
        running: bool,
        last_start: Option<DateTime<Utc>>,
    },
    /// A systemd unit's state ("active", "inactive", "failed"...).
    Unit { scope: String, state: String },
    /// A Docker container's last run, as the host's script wrote it at
    /// `written_at`.
    Container {
        scope: String,
        running: bool,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
        exit_code: Option<i64>,
        oom_killed: bool,
        written_at: DateTime<Utc>,
    },
}

/// Which incident a diagnosis is about: a key and its incident's start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentRef {
    pub key: TargetKey,
    pub started_at: DateTime<Utc>,
}

/// Another target whose incident opened close to this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoFailure {
    pub target: TargetId,
    pub target_name: String,
    pub started_at: DateTime<Utc>,
}

/// The cause category of an incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Crash,
    CleanStop,
    Planned,
    Unknown,
}

impl Cause {
    /// "crash", "clean_stop", "planned" or "unknown".
    pub fn tag(&self) -> &'static str {
        match self {
            Cause::Crash => "crash",
            Cause::CleanStop => "clean_stop",
            Cause::Planned => "planned",
            Cause::Unknown => "unknown",
        }
    }

    /// The cause a stored tag names, `None` for anything else.
    pub fn from_tag(s: &str) -> Option<Self> {
        [
            Cause::Crash,
            Cause::CleanStop,
            Cause::Planned,
            Cause::Unknown,
        ]
        .into_iter()
        .find(|cause| cause.tag() == s)
    }
}

/// The operator's answer to "Planned?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Planned,
    NotPlanned,
}

impl Answer {
    /// "planned" or "not_planned".
    pub fn tag(&self) -> &'static str {
        match self {
            Answer::Planned => "planned",
            Answer::NotPlanned => "not_planned",
        }
    }

    /// The answer a stored tag names, `None` for anything else.
    pub fn from_tag(s: &str) -> Option<Self> {
        [Answer::Planned, Answer::NotPlanned]
            .into_iter()
            .find(|answer| answer.tag() == s)
    }
}

/// An answer, who gave it and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerRecord {
    pub answer: Answer,
    pub by: String,
    pub at: DateTime<Utc>,
}

/// What a diagnoser concluded about one incident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub cause: Cause,
    /// One line per piece of evidence, for a person to read.
    pub evidence: Vec<String>,
    /// The change event that explains the incident, when one does.
    pub explained_by: Option<i64>,
    /// Other targets that went down with it.
    pub shared_with: Vec<CoFailure>,
    /// When a planned window covering it ends.
    pub planned_until: Option<DateTime<Utc>>,
}

/// Everything a diagnoser is given about one incident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceBundle {
    pub incident: IncidentRef,
    /// The target's name as configured. The cause verifier's rules do not
    /// read it; it is here for slice 19's AI diagnoser, which reads the same
    /// bundle and writes for a person.
    pub target_name: String,
    /// The opening Down's reason, as text. Like `target_name`, kept for
    /// slice 19's diagnoser: the rules judge from evidence, not the probe's
    /// error.
    pub reason: Option<String>,
    /// The incident opened from `Unknown`: a Down BEACON never saw begin.
    pub opened_from_unknown: bool,
    /// When the Down was confirmed.
    pub detected_at: DateTime<Utc>,
    /// The target's scope keys.
    pub scope: Vec<String>,
    pub changes: Vec<StoredChangeEvent>,
    pub facts: Vec<Fact>,
    pub co_failures: Vec<CoFailure>,
    /// The target's own silences overlapping the incident (never global).
    pub target_silences: Vec<Silence>,
    /// One line per source that could not answer, with its reason.
    pub missing: Vec<String>,
    /// The verdicts of the diagnosers that ran before this one on the same
    /// incident, as `(id, verdict)` in the order they ran. The cause
    /// verifier runs first and is given none; slice 19's AI diagnoser,
    /// registered after it, reads the verifier's verdict here (the spec's
    /// seam).
    pub verdicts: Vec<(String, Verdict)>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn scope_keys_are_stable() {
        let exporter = TargetId("app01".into());
        let scope = Scope {
            items: vec![
                ScopeItem::Guest {
                    node: "pve1".into(),
                    kind: GuestKind::Ct,
                    vmid: 101,
                },
                ScopeItem::Guest {
                    node: "pve1".into(),
                    kind: GuestKind::Vm,
                    vmid: 100,
                },
                ScopeItem::Unit {
                    exporter: exporter.clone(),
                    name: "media.service".into(),
                },
                ScopeItem::Container {
                    exporter,
                    name: "media".into(),
                },
            ],
        };
        assert_eq!(
            scope.keys(),
            vec![
                "proxmox:pve1/ct/101".to_string(),
                "proxmox:pve1/vm/100".to_string(),
                "systemd:app01/media.service".to_string(),
                "docker:app01/media".to_string(),
            ]
        );
        assert!(!scope.is_empty());
        assert!(Scope::default().is_empty());
    }

    #[test]
    fn scope_guest_parses_ct_and_vm() {
        assert_eq!(
            ScopeItem::parse_guest("pve1/ct/101").unwrap(),
            ScopeItem::Guest {
                node: "pve1".into(),
                kind: GuestKind::Ct,
                vmid: 101,
            }
        );
        assert_eq!(
            ScopeItem::parse_guest("pve2/vm/100").unwrap(),
            ScopeItem::Guest {
                node: "pve2".into(),
                kind: GuestKind::Vm,
                vmid: 100,
            }
        );
    }

    #[test]
    fn stored_tags_read_back_as_what_wrote_them() {
        let actions = [
            (ChangeAction::Start, "start"),
            (ChangeAction::Stop, "stop"),
            (ChangeAction::Shutdown, "shutdown"),
            (ChangeAction::Reboot, "reboot"),
            (ChangeAction::Migrate, "migrate"),
            (
                ChangeAction::Kill {
                    signal: "TERM".into(),
                },
                "kill:TERM",
            ),
            // A kill whose signal the source did not give. Its tag must read
            // back too: a tag from_tag refuses makes the row Corrupt, and
            // with it every change_events_in read covering that scope.
            (
                ChangeAction::Kill {
                    signal: String::new(),
                },
                "kill:",
            ),
        ];
        for (action, tag) in actions {
            assert_eq!(action.tag(), tag);
            assert_eq!(ChangeAction::from_tag(tag), Some(action));
        }
        assert_eq!(ChangeAction::from_tag("restart"), None);

        let causes = [
            (Cause::Crash, "crash"),
            (Cause::CleanStop, "clean_stop"),
            (Cause::Planned, "planned"),
            (Cause::Unknown, "unknown"),
        ];
        for (cause, tag) in causes {
            assert_eq!(cause.tag(), tag);
            assert_eq!(Cause::from_tag(tag), Some(cause));
        }
        assert_eq!(Cause::from_tag("shared"), None);

        for (answer, tag) in [
            (Answer::Planned, "planned"),
            (Answer::NotPlanned, "not_planned"),
        ] {
            assert_eq!(answer.tag(), tag);
            assert_eq!(Answer::from_tag(tag), Some(answer));
        }
        assert_eq!(Answer::from_tag("maybe"), None);
    }

    #[test]
    fn a_guest_string_without_kind_is_an_error() {
        let err = ScopeItem::parse_guest("pve/105").unwrap_err();
        assert!(err.contains("ct") && err.contains("vm"), "{err}");
        for bad in [
            "pve/lxc/105",
            "/ct/105",
            "pve/ct/",
            "pve/ct/abc",
            "pve1/ct/101/x",
        ] {
            assert!(
                ScopeItem::parse_guest(bad).is_err(),
                "{bad} should not parse"
            );
        }
    }
    #[test]
    fn a_node_parses_and_keys_as_proxmox_node() {
        assert_eq!(
            ScopeItem::parse_node("pve1").unwrap(),
            ScopeItem::Node {
                node: "pve1".into()
            }
        );
        assert_eq!(
            ScopeItem::parse_node("pve1").unwrap().key(),
            "proxmox:node/pve1"
        );
        for bad in ["", "pve/1", "/pve"] {
            assert!(ScopeItem::parse_node(bad).is_err(), "{bad:?}");
        }
    }
}
