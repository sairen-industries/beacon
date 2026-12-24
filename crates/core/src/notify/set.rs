//! The notifiers alerting uses right now.
//!
//! Rationale: notifiers were fixed at startup, so a settings save changed the
//! file but not the alerting. One shared handle lets every reload swap them
//! for every running task at once: each probe takes a snapshot when it
//! delivers, so a swap reaches the next alert of every target without
//! restarting any task.

use std::sync::{Arc, PoisonError, RwLock};

use crate::notify::Notifier;

/// One immutable list of notifiers, shared by every probe that snapshots it.
type Notifiers = Arc<Vec<Arc<dyn Notifier>>>;

/// The notifiers alerting uses right now, swappable on reload.
///
/// Cloning is cheap and every clone shares the same list.
#[derive(Clone, Default)]
pub struct NotifierSet(Arc<RwLock<Notifiers>>);

impl NotifierSet {
    /// A set holding `notifiers`.
    pub fn new(notifiers: Vec<Arc<dyn Notifier>>) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(notifiers))))
    }

    /// The current list; cheap (one Arc clone). A poisoned lock yields the
    /// last list written, never an empty one.
    pub fn snapshot(&self) -> Notifiers {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Swap in `notifiers` for every holder of this set.
    pub fn replace(&self, notifiers: Vec<Arc<dyn Notifier>>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(notifiers);
    }
}

impl From<Vec<Arc<dyn Notifier>>> for NotifierSet {
    fn from(notifiers: Vec<Arc<dyn Notifier>>) -> Self {
        Self::new(notifiers)
    }
}

impl std::fmt::Debug for NotifierSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self
            .snapshot()
            .iter()
            .map(|n| n.name().to_string())
            .collect();
        f.debug_tuple("NotifierSet").field(&names).finish()
    }
}
