//! The program's calls that wait for the hold, and how much the worker
//! wants the hold because of them.
//!
//! A grant serves every call that waits at that moment. A call returns the
//! token only if the worker still has the hold under it: what the program
//! takes for success does not depend on when its tasks run.

use std::collections::BTreeMap;

use noxerve_replication::hold::Wish;

use super::{HoldError, HoldRt, LostReason, Token};

/// A call that has not returned yet.
enum Call {
    /// An `acquire` that waits.
    Acquires,
    /// A `try_acquire` that waits.
    Tries,
    /// The worker has the hold under this token, and the call has not
    /// heard of it. `tries` if it is a `try_acquire`.
    Got { token: Token, tries: bool },
    /// It got the hold, and the epoch ended before it heard of it.
    Ended { token: Token, why: LostReason },
}

#[derive(Default)]
pub(super) struct Calls {
    /// The worker wants the hold until its program lets go of it: a call
    /// returned the token, another worker handed it the hold, or the
    /// runtime library assigns the hold.
    wants: bool,
    /// The program is letting go of the hold the worker has.
    lets_go: bool,
    /// By number, in the order they came.
    calls: BTreeMap<u64, Call>,
    next: u64,
}

impl Calls {
    /// How much the worker wants the hold now. It contends while it wants
    /// anything, and holds only while it does.
    pub(super) fn wish(&self) -> Wish {
        let wish = |c: &Call| match c {
            Call::Acquires => Wish::Hold,
            Call::Got { .. } if !self.lets_go => Wish::Hold,
            Call::Tries => Wish::Attempt,
            Call::Got { .. } | Call::Ended { .. } => Wish::Nothing,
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

    /// The program lets go of the hold if the worker `holds` it, and wants
    /// it no more. Calls that still wait for it go on.
    pub(super) fn let_go(&mut self, holds: bool) {
        self.wants = false;
        self.lets_go = holds;
    }

    /// The worker got the hold: whoever waits has it.
    pub(super) fn granted(&mut self, token: Token) {
        for call in self.calls.values_mut() {
            let tries = match call {
                Call::Acquires => false,
                Call::Tries => true,
                Call::Got { .. } | Call::Ended { .. } => continue,
            };
            *call = Call::Got { token, tries };
        }
    }

    /// The epoch the worker had has ended. An `acquire` that has not heard
    /// of it goes on waiting, unless the program let go of the hold: asking
    /// again would claim it back from whoever has it next.
    pub(super) fn ended(&mut self, why: LostReason) {
        let let_go = std::mem::take(&mut self.lets_go);
        for call in self.calls.values_mut() {
            if let Call::Got { token, tries } = *call {
                *call = match tries || let_go {
                    true => Call::Ended { token, why },
                    false => Call::Acquires,
                };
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

    /// What call `id` returns now, unless it goes on waiting.
    fn result(&mut self, id: u64) -> Option<Result<Token, HoldError>> {
        let result = match *self.calls.get(&id)? {
            Call::Acquires | Call::Tries => return None,
            Call::Got { token, .. } => Ok(token),
            Call::Ended { token, why } => Err(HoldError::Ended(token, why)),
        };
        self.calls.remove(&id);
        self.wants |= result.is_ok();
        Some(result)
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

    /// What the call returns now, unless it goes on waiting.
    pub(super) fn result(&self, calls: &mut Calls) -> Option<Result<Token, HoldError>> {
        calls.result(self.id)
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
