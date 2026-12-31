//! The renewals that run now, for a process that is asked to stop: it waits for
//! those, and none starts any more that no request needs.

use std::collections::BTreeSet;
use std::sync::Arc;

use tokio::sync::watch;

use super::OAuthStore;

#[derive(Default)]
struct State {
    /// By seat key: its token call or the save of what that brought.
    seats: BTreeSet<String>,
    is_stopping: bool,
}

/// Cheap to clone; every clone is the same.
#[derive(Clone, Default)]
pub(super) struct UnderWay(Arc<watch::Sender<State>>);

/// The renewal of a login is under way until this is dropped.
pub(super) struct Running {
    under_way: UnderWay,
    seat: String,
}

impl UnderWay {
    /// Begin the renewal of `seat`, whose refresh lock the caller holds. `None`
    /// once the stop has begun, unless a request needs it. Whether it has, and
    /// the entry it would wait for, are one step.
    pub(super) fn begin(&self, seat: &str, is_for_request: bool) -> Option<Running> {
        let mut has_begun = false;
        self.0.send_if_modified(|state| {
            has_begun = is_for_request || !state.is_stopping;
            has_begun && state.seats.insert(seat.to_string())
        });
        has_begun.then(|| Running {
            under_way: self.clone(),
            seat: seat.to_string(),
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let end = |state: &mut State| state.seats.remove(&self.seat);
        self.under_way.0.send_if_modified(end);
    }
}

impl OAuthStore {
    /// The process has been asked to stop: from now on only a request starts a
    /// renewal.
    pub fn begin_stop(&self) {
        let stop = |state: &mut State| state.is_stopping = true;
        self.inner.under_way.0.send_modify(stop);
    }

    pub(super) fn is_stopping(&self) -> bool {
        self.inner.under_way.0.borrow().is_stopping
    }

    /// Wait until no renewal is under way.
    pub async fn renewals_ended(&self) {
        let mut state = self.inner.under_way.0.subscribe();
        let ended = state.wait_for(|state| state.seats.is_empty()).await;
        drop(ended);
    }

    /// The logins whose renewal is under way, by seat key.
    #[must_use]
    pub fn renewals_under_way(&self) -> Vec<String> {
        let state = self.inner.under_way.0.borrow();
        state.seats.iter().cloned().collect()
    }
}

#[cfg(test)]
#[path = "under_way_tests.rs"]
mod tests;
