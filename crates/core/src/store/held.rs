//! Each check's newest state, held in memory beside the database.
//!
//! Rationale: when the database cannot take a write (a full disk, a
//! read-only volume), the scheduler's saves of a check's state fail and its
//! next probe would load the old row again. Thresholds would then never
//! count past one, or a change one short of a threshold would alert on every
//! probe. `SqliteStore` keeps here the newest state each check was saved
//! with, or first read as, and whether the database has it, so `load_state`
//! can answer from it when the database does not have that state or cannot
//! be read. A save marks its state unsaved before the write starts and
//! saved only after the write succeeds, so a save dropped mid-write (a
//! cancelled target drops its probe wherever it waits) leaves the newest
//! state pending, never the one before it. The store is the one place every save of a check's state passes
//! through, so holding it here touches none of the scheduler's alert code.
//!
//! A read only ever fills an empty slot. A read that began before a failed
//! save and finished after it would otherwise put the older row back.
//!
//! The map dies with the process: after a restart each check resumes from
//! its last saved row.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use crate::domain::{TargetKey, TargetState};

/// Each check's newest state, as last saved or first read, and whether the
/// database has it.
pub(crate) struct HeldStates {
    slots: Mutex<HashMap<TargetKey, Held>>,
}

/// One check's newest state.
struct Held {
    state: TargetState,
    /// Whether the database holds `state`.
    saved: bool,
}

impl HeldStates {
    pub(crate) fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// The database accepted `state`.
    pub(crate) fn saved(&self, key: &TargetKey, state: &TargetState) {
        self.put(key, state, true);
    }

    /// `state` is now the newest, and the database does not have it: its
    /// write has not finished, or was refused.
    pub(crate) fn unsaved(&self, key: &TargetKey, state: &TargetState) {
        self.put(key, state, false);
    }

    /// The database answered `state` for `key`. Fills an empty slot only:
    /// after that the slot changes on saves alone, which are the only way a
    /// check's state changes.
    pub(crate) fn read(&self, key: &TargetKey, state: &TargetState) {
        self.lock().entry(key.clone()).or_insert_with(|| Held {
            state: state.clone(),
            saved: true,
        });
    }

    /// The state the database does not have, if a save of it failed.
    pub(crate) fn pending(&self, key: &TargetKey) -> Option<TargetState> {
        self.lock()
            .get(key)
            .filter(|held| !held.saved)
            .map(|held| held.state.clone())
    }

    /// The newest state known for `key`, saved or not.
    pub(crate) fn newest(&self, key: &TargetKey) -> Option<TargetState> {
        self.lock().get(key).map(|held| held.state.clone())
    }

    /// Re-key every held state belonging to `old` under `new`.
    pub(crate) fn rename_target(
        &self,
        old: &crate::domain::TargetId,
        new: &crate::domain::TargetId,
    ) {
        if old == new {
            return;
        }
        let mut slots = self.lock();
        let moving: Vec<(TargetKey, Held)> = slots
            .keys()
            .filter(|k| &k.target == old)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|k| slots.remove(&k).map(|v| (k, v)))
            .collect();
        for (mut key, held) in moving {
            key.target = new.clone();
            slots.insert(key, held);
        }
    }

    fn put(&self, key: &TargetKey, state: &TargetState, saved: bool) {
        self.lock().insert(
            key.clone(),
            Held {
                state: state.clone(),
                saved,
            },
        );
    }

    /// The map, never held across an `await` or a database call.
    fn lock(&self) -> MutexGuard<'_, HashMap<TargetKey, Held>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use crate::domain::{HealthState, TargetId};

    fn key(metric: &str) -> TargetKey {
        TargetKey::new(TargetId("shop".into()), "p", metric)
    }

    /// A distinct state per `failures`.
    fn state(failures: u32) -> TargetState {
        let mut s = TargetState::unknown(DateTime::<Utc>::UNIX_EPOCH);
        s.state = HealthState::Up;
        s.consecutive_failures = failures;
        s
    }

    #[test]
    fn an_unsaved_state_is_pending_until_a_save_succeeds() {
        let held = HeldStates::new();
        let k = key("uptime");
        held.unsaved(&k, &state(1));
        assert_eq!(held.pending(&k), Some(state(1)));
        held.saved(&k, &state(2));
        assert_eq!(held.pending(&k), None);
        assert_eq!(held.newest(&k), Some(state(2)));
    }

    #[test]
    fn a_read_never_replaces_a_held_state() {
        let held = HeldStates::new();
        let k = key("uptime");
        held.unsaved(&k, &state(2));
        held.read(&k, &state(1));
        assert_eq!(
            held.pending(&k),
            Some(state(2)),
            "a read put an older row back over an unsaved state"
        );

        let held = HeldStates::new();
        held.saved(&k, &state(2));
        held.read(&k, &state(1));
        assert_eq!(
            held.newest(&k),
            Some(state(2)),
            "a read replaced the newest saved state"
        );
    }

    #[test]
    fn a_read_fills_an_empty_slot() {
        let held = HeldStates::new();
        let k = key("uptime");
        held.read(&k, &state(1));
        assert_eq!(held.newest(&k), Some(state(1)));
        assert_eq!(held.pending(&k), None);
    }

    #[test]
    fn checks_do_not_share_a_slot() {
        let held = HeldStates::new();
        let (a, b) = (key("uptime"), key("latency"));
        held.unsaved(&a, &state(1));
        held.saved(&b, &state(2));
        assert_eq!(held.pending(&a), Some(state(1)));
        assert_eq!(held.pending(&b), None);
        assert_eq!(held.newest(&a), Some(state(1)));
        assert_eq!(held.newest(&b), Some(state(2)));
    }
}
