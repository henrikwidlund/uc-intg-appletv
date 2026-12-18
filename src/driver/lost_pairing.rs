// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The devices that rejected the credentials of the driver, for the setup flow. Pairing again
//! fixes such a device. A device is not marked when another device answers at its address, or
//! when it cannot be reached.
//!
//! The link of a device sets the mark of the device from each status of its actor. The setup
//! reads the marks while it builds a page: without a wait and without I/O. The device manager
//! removes the mark of a removed device, and of a device whose actor or link panicked, see
//! [`crate::panics`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The keys of the devices that rejected the credentials. Clones share the keys.
#[derive(Debug, Clone, Default)]
pub struct LostPairings(Arc<Mutex<HashSet<Arc<str>>>>);

impl LostPairings {
    /// Returns `true` if the device with `key` rejected the credentials.
    pub fn contains(&self, key: &str) -> bool {
        self.keys().contains(key)
    }

    /// The mark of the device with `key`, for its link. It starts as not set.
    pub fn mark(&self, key: Arc<str>) -> PairingMark {
        PairingMark {
            key,
            lost: false,
            all: self.clone(),
        }
    }

    /// Remove the mark of a removed device, or of a device whose actor or link panicked. Its
    /// link must not run anymore.
    pub fn remove(&self, key: &str) {
        self.keys().remove(key);
    }

    /// The keys. A writer cannot leave them half changed, so a poisoned lock is used as it is.
    fn keys(&self) -> MutexGuard<'_, HashSet<Arc<str>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The mark of one device in [`LostPairings`].
#[derive(Debug)]
pub struct PairingMark {
    key: Arc<str>,
    /// The value that was set last: the lock is taken only for a change.
    lost: bool,
    all: LostPairings,
}

impl PairingMark {
    /// Set whether the device rejected the credentials.
    pub fn set(&mut self, lost: bool) {
        if lost == self.lost {
            return;
        }
        self.lost = lost;
        if lost {
            self.all.keys().insert(self.key.clone());
        } else {
            self.all.keys().remove(&*self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_sets_only_its_own_device() {
        let lost = LostPairings::default();
        let mut tv = lost.mark("tv".into());
        let mut den = lost.mark("den".into());
        assert!(!lost.contains("tv"));

        tv.set(true);
        tv.set(true);
        assert!(lost.contains("tv"));
        assert!(!lost.contains("den"));
        assert!(!lost.contains("unknown"));

        den.set(true);
        tv.set(false);
        assert!(!lost.contains("tv"));
        assert!(lost.contains("den"));
    }

    #[test]
    fn remove_removes_the_mark_of_a_removed_device() {
        let lost = LostPairings::default();
        lost.mark("tv".into()).set(true);
        lost.remove("tv");
        assert!(!lost.contains("tv"));
        // A key without a mark changes nothing.
        lost.remove("unknown");
        // A new device with the same key starts as not set, and its mark can be set.
        let mut mark = lost.mark("tv".into());
        assert!(!lost.contains("tv"));
        mark.set(true);
        assert!(lost.contains("tv"));
    }
}
