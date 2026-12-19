//! The program's calls that wait for the hold, and how much the worker
//! wants the hold because of them.
//!
//! A grant serves every call that waits at that moment. Each returns the
//! token, also if another part of the program lets the hold go before the
//! call hears of it: what the program gets does not depend on when its
//! tasks run.

use std::collections::BTreeMap;

use noxerve_replication::hold::Wish;

use super::{HoldRt, Token};

/// A call that has not returned yet.
enum Call {
    /// An `acquire` that waits.
    Acquires,
    /// A `try_acquire` that waits.
    Tries,
    /// It got the hold under this token. `keeps` until the program lets
    /// the hold go.
    Got { token: Token, keeps: bool },
}

#[derive(Default)]
pub(super) struct Calls {
    /// The worker wants the hold until its program lets go of it: a call
    /// returned the token, another worker handed it the hold, or the
    /// runtime library assigns the hold.
    wants: bool,
    /// By number, in the order they came.
    calls: BTreeMap<u64, Call>,
    next: u64,
}

impl Calls {
    /// How much the worker wants the hold now. It contends while it wants
    /// anything, and holds only while it does.
    pub(super) fn wish(&self) -> Wish {
        let wish = |c: &Call| match c {
            Call::Acquires | Call::Got { keeps: true, .. } => Wish::Hold,
            Call::Tries => Wish::Attempt,
            Call::Got { keeps: false, .. } => Wish::Nothing,
        };
        let calls = self.calls.values().map(wish).max();
        match self.wants {
            true => Wish::Hold,
            false => calls.unwrap_or(Wish::Nothing),
        }
    }

    /// The worker wants the hold from now on, until its program lets go.
    pub(super) fn want(&mut self) {
        self.wants = true;
    }

    /// The program lets the hold go. Calls that still wait for it go on.
    pub(super) fn let_go(&mut self) {
        self.wants = false;
        for call in self.calls.values_mut() {
            if let Call::Got { keeps, .. } = call {
                *keeps = false;
            }
        }
    }

    /// The worker got the hold: whoever waits has it.
    pub(super) fn granted(&mut self, token: Token) {
        for call in self.calls.values_mut() {
            if !matches!(call, Call::Got { keeps: false, .. }) {
                *call = Call::Got { token, keeps: true };
            }
        }
    }

    /// Whether a `try_acquire` waits.
    pub(super) fn tries(&self) -> bool {
        self.calls.values().any(|c| matches!(c, Call::Tries))
    }

    fn begin(&mut self, call: Call) -> u64 {
        let id = self.next;
        self.next += 1;
        self.calls.insert(id, call);
        id
    }

    /// The token that call `id` got, which it returns now.
    fn token(&mut self, id: u64) -> Option<Token> {
        let Some(&Call::Got { token, keeps }) = self.calls.get(&id) else {
            return None;
        };
        self.calls.remove(&id);
        self.wants |= keeps;
        Some(token)
    }
}

/// A call under way. One that is dropped before it returned wants nothing
/// any more: a hold that came for it alone is let go.
pub(super) struct Waiting<'a> {
    rt: &'a HoldRt,
    id: u64,
}

impl<'a> Waiting<'a> {
    /// An `acquire` that begins, or a `try_acquire` if it only `tries`.
    pub(super) fn begin(rt: &'a HoldRt, calls: &mut Calls, tries: bool) -> Self {
        let id = calls.begin(match tries {
            true => Call::Tries,
            false => Call::Acquires,
        });
        Self { rt, id }
    }

    pub(super) fn token(&self, calls: &mut Calls) -> Option<Token> {
        calls.token(self.id)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut st = self.rt.lock();
        if st.calls.calls.remove(&self.id).is_some() && !st.contends() {
            // Between rounds, it releases a hold it got meanwhile, or an
            // epoch it kept for a handover.
            self.rt.wake.notify_one();
        }
    }
}
