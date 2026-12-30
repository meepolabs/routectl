//! What one client request did with each stored login: which token it was
//! given last, and whether it has made its one call to the token endpoint.
//!
//! The router enters the record once around the walk of a request, so it
//! covers every retry and every chain entry. It is a task-local: a future
//! moved to another task keeps it, a task spawned from inside the walk does
//! not have it. Code with no request behind it (the background check, the
//! CLI) runs without one, and is then taken to use the current token and to
//! have a call to spend.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use super::store::IssuedToken;

/// A token as its caller saw it, with the number of refused renewals it had
/// then.
#[derive(Clone)]
pub(super) struct SeenToken {
    pub(super) token: Arc<IssuedToken>,
    refusals: u64,
}

impl SeenToken {
    pub(super) fn now(token: &Arc<IssuedToken>) -> Self {
        Self {
            token: token.clone(),
            refusals: token.refusals(),
        }
    }

    /// Whether the renewal of `current`, if that is still this token, was
    /// refused since.
    pub(super) fn was_refused_since(&self, current: &Arc<IssuedToken>) -> bool {
        Arc::ptr_eq(&self.token, current) && current.refusals() > self.refusals
    }
}

#[derive(Default)]
struct LoginUse {
    given: Option<SeenToken>,
    has_spent_call: bool,
}

tokio::task_local! {
    /// By seat key.
    static LOGINS: RefCell<BTreeMap<String, LoginUse>>;
    static BEGAN: Instant;
    static IS_PROBE: Cell<bool>;
}

/// Run `walk`, the whole dispatch of one client request, with a record of its
/// own.
pub async fn per_request<F: Future>(walk: F) -> F::Output {
    let walk = LOGINS.scope(RefCell::default(), walk);
    let walk = IS_PROBE.scope(Cell::new(false), walk);
    BEGAN.scope(Instant::now(), walk).await
}

/// Note that the calling request is an availability probe, whose failures never
/// set a login aside.
pub fn mark_probe() {
    let _ = IS_PROBE.try_with(|is_probe| is_probe.set(true));
}

pub(super) fn is_probe() -> bool {
    IS_PROBE.try_with(Cell::get).unwrap_or(false)
}

/// When the calling request began; `None` for a caller with no request.
pub(super) fn began() -> Option<Instant> {
    BEGAN.try_with(|began| *began).ok()
}

/// Whether the token this request was last given for `seat` is no longer the
/// one stored. `false` when it was given none.
#[must_use]
pub fn is_token_replaced(seat: &str) -> bool {
    given(seat).is_some_and(|given| given.token.is_replaced())
}

/// Note that the token this request was last given for `seat` served it.
pub fn mark_token_served(seat: &str) {
    if let Some(given) = given(seat) {
        given.token.mark_served();
    }
}

pub(super) fn given(seat: &str) -> Option<SeenToken> {
    LOGINS
        .try_with(|logins| logins.borrow().get(seat)?.given.clone())
        .ok()
        .flatten()
}

pub(super) fn note_given(seat: &str, token: &Arc<IssuedToken>) {
    with_login(seat, |login| login.given = Some(SeenToken::now(token)));
}

/// Spend this request's one call to the token endpoint for `seat`, returning
/// whether it still had it.
pub(super) fn spend_call(seat: &str) -> bool {
    with_login(seat, |login| {
        !std::mem::replace(&mut login.has_spent_call, true)
    })
    .unwrap_or(true)
}

/// Whether the caller runs for a client request.
pub(super) fn is_entered() -> bool {
    LOGINS.try_with(|_| ()).is_ok()
}

fn with_login<R>(seat: &str, change: impl FnOnce(&mut LoginUse) -> R) -> Option<R> {
    LOGINS
        .try_with(|logins| change(logins.borrow_mut().entry(seat.to_string()).or_default()))
        .ok()
}
