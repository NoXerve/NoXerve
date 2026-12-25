//! Task groups: several calls that end together, by one deadline.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::time::Duration;

use crate::call::{Call, Deadline, DeadlineState, Outgoing};
use crate::gather::{Gather, Unordered};
use crate::law::Law;
use crate::{Error, Payload};

/// Runs `f` with a task group that ends `within` from now, and gathers the
/// answers of the calls made in it that were not joined.
///
/// Every call in the task group ends by the earlier of its own deadline and
/// the task group's. A call's [`Task`] cannot leave the task group: the
/// borrow checker refuses it, so no call outlives the task group that made
/// it. The answers
/// come back [`Unordered`].
///
/// ```ignore
/// let parts = noxerve::scope(Duration::from_millis(300), |s| {
///     for shard in &shards {
///         if let Ok(args) = Payload::encode(&query) {
///             s.call(functions::index::SEARCH.call_key(shard, args));
///         }
///     }
/// });
/// let top = parts.at_least(3)?.try_map(decode_hits).reduce(); // Hits: CommutativeMonoid
/// ```
///
/// The runtime library chooses how many of the calls run at once. A hosted
/// component runs one call at a time, so in this version the calls run one
/// after another, each as it is made, which is one of the schedules the
/// task group allows.
pub fn scope<F>(within: Duration, f: F) -> Gather<Payload, Unordered>
where
    F: for<'s> FnOnce(&'s Scope<'s>),
{
    let group = Scope {
        deadline: Deadline::after(within),
        parts: RefCell::new(Vec::new()),
        send: &Outgoing::send,
        invariant: PhantomData,
    };
    f(&group);
    group.gather()
}

/// How a task group sends a call; a test replaces it.
type Send<'a> = &'a dyn Fn(Outgoing) -> Result<Payload, Error>;

/// The calls made in one task group, made by [`scope`].
pub struct Scope<'s> {
    deadline: Deadline,
    parts: RefCell<Vec<Option<Result<Payload, Error>>>>,
    send: Send<'s>,
    invariant: PhantomData<&'s mut &'s ()>,
}

impl<'s> Scope<'s> {
    /// The task group's deadline.
    pub fn deadline(&self) -> Deadline {
        self.deadline
    }

    /// Makes `call` in the task group. The call needs no deadline of its own;
    /// it ends by the task group's in any case.
    pub fn call<L: Law, D: DeadlineState>(&'s self, call: Call<L, D>) -> Task<'s> {
        let answer = (self.send)(call.bounded(self.deadline));
        let mut parts = self.parts.borrow_mut();
        parts.push(Some(answer));
        Task {
            group: self,
            index: parts.len() - 1,
        }
    }

    /// The answers not joined. Called once the task group's closure has
    /// returned, so no task of the task group is left.
    fn gather(&self) -> Gather<Payload, Unordered> {
        Gather::from_results(self.parts.take().into_iter().flatten())
    }
}

/// A call made in a task group, a [`Scope`]. Joining it takes its answer out
/// of the task group's gather; a task that is not joined leaves its answer there.
pub struct Task<'s> {
    group: &'s Scope<'s>,
    index: usize,
}

impl Task<'_> {
    /// The call's answer.
    pub fn join(self) -> Result<Payload, Error> {
        self.group.parts.borrow_mut()[self.index]
            .take()
            .expect("a task is joined once")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;
    use crate::call::Function;
    use crate::law::{Once, ReadOnly};

    fn text(s: &str) -> Payload {
        Payload::encode(&Value::Text(s.into())).unwrap()
    }

    #[test]
    fn gathers_what_is_not_joined() {
        const GET: Function<ReadOnly> = Function::new("notes.get");
        const CHARGE: Function<Once> = Function::new("billing.charge");
        let send = |call: Outgoing| {
            assert!(call.deadline.remaining() <= Duration::from_secs(1));
            if call.function == "billing.charge" {
                Err(Error::Timeout)
            } else {
                Ok(text(call.function))
            }
        };
        let group = Scope {
            deadline: Deadline::after(Duration::from_secs(1)),
            parts: RefCell::new(Vec::new()),
            send: &send,
            invariant: PhantomData,
        };
        let joined = group.call(GET.call_key("a", text("a")).within(Duration::from_secs(60)));
        group.call(GET.call_key("b", text("b")));
        group.call(CHARGE.call_key("c", text("c")));
        assert_eq!(
            joined.join().unwrap().decode().unwrap(),
            Value::Text("notes.get".into())
        );
        let gather = group.gather();
        assert_eq!((gather.len(), gather.failures().len()), (1, 1));
    }
}
