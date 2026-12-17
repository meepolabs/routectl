//! A per-request slot holding the in-flight stream attempt's first-event
//! opening usage, for a caller that wants to show that count before the
//! attempt commits.

use std::sync::{Arc, Mutex, PoisonError};

use routectl_core::{ChatChunk, OpeningUsage};

#[derive(Debug, Default)]
struct SlotState {
    attempt: u32,
    opening: Option<OpeningUsage>,
    served: Option<u32>,
}

/// A per-request slot the stream dispatch fills with a copy of each
/// attempt's first-event [`OpeningUsage`].
#[derive(Debug, Clone, Default)]
pub struct AttemptOpening {
    state: Arc<Mutex<SlotState>>,
}

impl AttemptOpening {
    /// An empty slot: no attempt has begun.
    pub fn new() -> Self {
        Self::default()
    }

    /// The in-flight attempt's id (1-based, counted per request) and a copy
    /// of the first opening usage it carried, while that attempt has neither
    /// failed nor been dropped before content. After a commit it keeps the
    /// serving attempt's value.
    pub fn read(&self) -> Option<(u32, OpeningUsage)> {
        let state = self.lock();
        state
            .opening
            .as_ref()
            .map(|opening| (state.attempt, opening.clone()))
    }

    /// The id of the attempt that reached content and committed, if any.
    pub fn served(&self) -> Option<u32> {
        self.lock().served
    }

    // Every critical section is synchronous; a poisoned lock still holds a
    // consistent value, since no write panics half-way.
    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One stream attempt's hold on the slot. Beginning one starts a new
/// attempt id and empties the slot; dropping it before [`Self::commit`]
/// empties it again. Offers and clears apply only while the slot's attempt
/// id is still this guard's.
pub(super) struct AttemptGuard {
    slot: Option<AttemptOpening>,
    attempt: u32,
    committed: bool,
}

impl AttemptGuard {
    pub(super) fn begin(slot: Option<&AttemptOpening>) -> Self {
        let attempt = slot.map_or(0, |slot| {
            let mut state = slot.lock();
            state.attempt += 1;
            state.opening = None;
            state.attempt
        });
        Self {
            slot: slot.cloned(),
            attempt,
            committed: false,
        }
    }

    /// Keep a copy of `chunk`'s first-event opening usage, unless this
    /// attempt already holds one.
    pub(super) fn offer(&self, chunk: &ChatChunk) {
        let Some(usage) = chunk
            .upstream_meta
            .as_ref()
            .and_then(|meta| meta.opening_usage.as_ref())
        else {
            return;
        };
        self.with_own_attempt(|state| {
            if state.opening.is_none() {
                state.opening = Some(usage.clone());
            }
        });
    }

    /// Record this attempt as the one that served; its value stays.
    pub(super) fn commit(mut self) {
        self.committed = true;
        let attempt = self.attempt;
        self.with_own_attempt(|state| state.served = Some(attempt));
    }

    fn with_own_attempt(&self, f: impl FnOnce(&mut SlotState)) {
        let Some(slot) = &self.slot else {
            return;
        };
        let mut state = slot.lock();
        if state.attempt == self.attempt {
            f(&mut state);
        }
    }
}

impl Drop for AttemptGuard {
    fn drop(&mut self) {
        if !self.committed {
            self.with_own_attempt(|state| state.opening = None);
        }
    }
}

#[cfg(test)]
#[path = "attempt_opening_tests.rs"]
mod tests;
