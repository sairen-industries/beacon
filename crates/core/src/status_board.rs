//! Each analyst's learning status, per target, for the API to read.
//!
//! Rationale (row 3.8): an empty signals list looks the same whether an
//! analyst is learning, broken or simply quiet. The board tells those
//! apart. Hosts and runners write it: a runner after each successful
//! `observe` or `restore` and when it is disabled, and a host for each
//! analyst that does not apply, for each analyst it drops, and when it
//! stops. `GET /api/targets/{id}/analysts` reads it.
//!
//! It lives in memory only. After a restart it is rebuilt as each host
//! restores its analysts and publishes their status straight after, which
//! is why a restored analyst shows its saved progress rather than starting
//! over at zero.
//!
//! The lock is a `std::sync::RwLock`, not an async one: every critical
//! section is a map lookup or insert and never awaits. A poisoned lock is
//! recovered rather than propagated, because a panic elsewhere must never
//! take the status endpoint, or an analyst host, down with it.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

use crate::domain::{AnalystStatus, TargetId};

/// One analyst's status for one target, as `GET /api/targets/{id}/analysts`
/// returns it.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AnalystStatusEntry {
    /// The plugin that declared the analyst.
    pub plugin: String,
    /// The analyst's id within that plugin.
    pub analyst: String,
    /// What it is doing for this target.
    pub status: AnalystStatus,
}

/// (target, plugin id, analyst id): the map's order is the API's order.
type Key = (TargetId, String, String);

/// Every analyst's status, keyed by (target, plugin, analyst).
///
/// Cheap to clone: every clone shares one map.
#[derive(Clone, Default)]
pub struct AnalystStatusBoard {
    entries: Arc<RwLock<BTreeMap<Key, AnalystStatus>>>,
}

impl AnalystStatusBoard {
    /// Record `status` for one analyst of `target`, replacing any earlier
    /// one.
    pub fn set(&self, target: &TargetId, plugin: &str, analyst: &str, status: AnalystStatus) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                (target.clone(), plugin.to_string(), analyst.to_string()),
                status,
            );
    }

    /// Forget one analyst of `target`, which its host no longer runs.
    pub fn remove(&self, target: &TargetId, plugin: &str, analyst: &str) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(target.clone(), plugin.to_string(), analyst.to_string()));
    }

    /// Forget every analyst of `target`, whose host has stopped.
    pub fn remove_target(&self, target: &TargetId) {
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(t, _, _), _| t != target);
    }

    /// Every analyst's status for `target`, sorted by plugin then analyst
    /// (the map's own key order).
    pub fn for_target(&self, target: &TargetId) -> Vec<AnalystStatusEntry> {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|((t, _, _), _)| t == target)
            .map(|((_, plugin, analyst), status)| AnalystStatusEntry {
                plugin: plugin.clone(),
                analyst: analyst.clone(),
                status: status.clone(),
            })
            .collect()
    }
}
