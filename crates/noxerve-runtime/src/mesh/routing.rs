//! Calls that this worker routes: carries out what the `calls` state
//! machine decides.
//!
//! A call waits for every attempt that is under way, and for the machine to
//! move it on when the worker it waits for is in doubt. The first
//! answer is the call's. A failure that says a worker ran nothing of the
//! call, a refusal among them, is the call's failure only if no other
//! attempt may have run, or still runs ([`calls::Tried`]). An attempt that a worker
//! answers with `timeout` when the call's own deadline is at most [`SKEW`]
//! ticks away ends the call: the worker saw the deadline that every
//! attempt shares pass. One that comes sooner is the callee's own, and the
//! call is tried again as its law allows. The attempts still under way
//! then end on their own, as they finish the records of an effect key and
//! say how the worker they went to is doing.

use std::future::poll_fn;
use std::task::Poll;

use super::*;
use crate::driver::BoxFuture;

/// How many ticks of this worker's pacer the pacer of a worker that
/// answers `timeout` may run ahead of it, for the answer to say that the
/// call's deadline passed.
pub(super) const SKEW: u64 = 2;

/// The calls that this worker routes, by the number the machine gave them:
/// where each hears of an attempt that none of its own steps gave.
#[derive(Default)]
pub(super) struct Routed(Mutex<BTreeMap<u64, mpsc::UnboundedSender<calls::Output>>>);

impl Routed {
    /// Tells the call that `output` is about.
    pub(super) fn tell(&self, output: calls::Output) {
        // A call ends here too: its last attempt had no worker left.
        let (calls::Output::Send { id, .. } | calls::Output::Return(id)) = output else {
            return;
        };
        if let Some(call) = self.0.lock().expect("routed lock").get(&id) {
            let _ = call.send(output);
        }
    }
}

/// A call being routed: it is forgotten once nobody waits for it.
struct Call<'a> {
    mesh: &'a Mesh,
    id: u64,
    moves: mpsc::UnboundedReceiver<calls::Output>,
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        let mut routed = self.mesh.routed.0.lock().expect("routed lock");
        routed.remove(&self.id);
        drop(routed);
        self.mesh.step_calls(calls::Input::Dropped(self.id));
    }
}

/// A call to a worker that has not ended.
struct UnderWay<'a> {
    mesh: &'a Mesh,
    target: Option<WorkerId>,
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        if let Some(target) = self.target {
            self.mesh.step_calls(calls::Input::Abandoned(target));
        }
    }
}

/// How an attempt ended.
struct Ended {
    target: WorkerId,
    answer: Answer,
    /// Whether it went out: not if no link to the worker opened.
    sent: bool,
}

/// An attempt that is under way.
type Attempt = BoxFuture<'static, Ended>;

/// The next of `attempts` that ends.
async fn ends(attempts: &mut Vec<Attempt>) -> Ended {
    poll_fn(|cx| {
        let mut all = attempts.iter_mut().enumerate();
        let ended = all.find_map(|(i, a)| match a.as_mut().poll(cx) {
            Poll::Ready(got) => Some((i, got)),
            Poll::Pending => None,
        });
        match ended {
            Some((i, got)) => {
                drop(attempts.swap_remove(i));
                Poll::Ready(got)
            }
            None => Poll::Pending,
        }
    })
    .await
}

impl Mesh {
    /// Whether a `timeout` answered now for a call with `deadline` is the
    /// callee's own, as a native function or a call it made may give: the
    /// call's deadline is more than [`SKEW`] ticks away, so the callee did
    /// not see it pass. Such a call may go to another worker, as after
    /// `unavailable`; any other `timeout` ends it.
    pub(crate) fn early(&self, deadline: Deadline) -> bool {
        deadline.tick().saturating_sub(self.driver.now()) > SKEW
    }

    /// The members that calls from here go to last.
    #[cfg(test)]
    pub(crate) fn doubted(&self) -> Vec<WorkerId> {
        self.core
            .lock()
            .expect("core lock")
            .calls
            .doubted()
            .to_vec()
    }

    /// Runs a call on the worker responsible for `key`: here, or
    /// forwarded once. That is the first worker in placement's ranking
    /// whose load, as this worker sees it, stays within the bound (bounded
    /// loads); with no worker overloaded, the first in rank. If the
    /// function's law allows it (`read-only` or `idempotent`), a failed
    /// attempt is tried on the next workers of that order. A `once`
    /// function goes out to one worker only, whatever the caller's hint
    /// says.
    pub(crate) async fn route(
        self: &Arc<Self>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        key: Vec<u8>,
        deadline: Deadline,
        from: Origin,
    ) -> Answer {
        let order = self.key_order(&key, true, calls::TRIES);
        self.routed(
            Some(order),
            true,
            0,
            function,
            args,
            handles,
            deadline,
            from,
        )
        .await
    }

    /// Runs a call without a key on one worker chosen by load: the
    /// cheapest, by calls in flight and latency, of two workers drawn from
    /// the view and, when `here` is true, this one (the power of two
    /// choices). Forwarded once if that is another worker. If the
    /// function's law allows it, a failed attempt is tried on a new choice
    /// among the workers not tried yet; a `once` function goes out to
    /// one worker only.
    pub(crate) async fn route_any(
        self: &Arc<Self>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        deadline: Deadline,
        from: Origin,
        here: bool,
    ) -> Answer {
        self.routed(None, here, 0, function, args, handles, deadline, from)
            .await
    }

    /// Drives a call the `calls` state machine routes: each attempt it
    /// asks for, until it gives the answer. Each send that goes out takes
    /// copies of the callables in the arguments. It goes to the workers of
    /// `order` first, or by load without one, and runs on this worker only
    /// if it may (`here`). `first` is the number of its first attempt.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn routed(
        self: &Arc<Self>,
        order: Option<Vec<WorkerId>>,
        here: bool,
        first: u32,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        deadline: Deadline,
        from: Origin,
    ) -> Answer {
        let repeat = self.may_repeat(&function);
        let (pedigree, _root) = match from.pedigree {
            Some(p) => (p, None),
            None => self.begin(None, &function, &args),
        };
        let from = Origin {
            pedigree: Some(pedigree),
            ..from
        };
        let route = calls::Input::Route {
            how: calls::How {
                order,
                here,
                request: pedigree.request,
                first,
            },
            own: self.own(),
            repeat,
            deadline: deadline.tick(),
            now: self.driver.now(),
        };
        let (mut call, mut next) = self.begin_route(route)?;
        let (function, args): (Arc<str>, Arc<[Value]>) = (function.into(), args.into());
        let handles: Arc<[Handle]> = handles.into();
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut answer = None;
        let mut tried = calls::Tried::default();
        loop {
            match next.take() {
                Some(calls::Output::Send { target, .. }) => {
                    tried.sent(target);
                    let these = handles.clone();
                    let (mesh, from) = (self.clone(), from.clone());
                    let (function, args) = (function.clone(), args.clone());
                    attempts.push(Box::pin(async move {
                        mesh.attempt(target, &function, &args, these, from, deadline, repeat)
                            .await
                    }));
                }
                Some(calls::Output::Return(_)) => {
                    for attempt in attempts {
                        self.driver.spawn(async move { drop(attempt.await) });
                    }
                    return tried.answer(answer.expect("an attempt ended"));
                }
                Some(calls::Output::Fail(_, f)) => return tried.answer(Err(f)),
                _ => {}
            }
            tokio::select! {
                biased;
                ended = ends(&mut attempts), if !attempts.is_empty() => {
                    let failure = ended.answer.as_ref().err().cloned();
                    // A worker that answers `timeout` when the deadline is
                    // near saw it pass, and every attempt shares it: the
                    // call ends with it, and goes to no other worker. Its
                    // pacer may run up to `SKEW` ticks ahead of this one's.
                    // A sooner `timeout` is the callee's own, as a native
                    // function or a call it made gives, and is tried again.
                    let timeout = failure.as_ref().is_some_and(|f| f.kind == FailureKind::Timeout);
                    let late = ended.sent && timeout && !self.early(deadline);
                    tried.attempted(ended.target, ended.sent, failure.as_ref());
                    answer = Some(ended.answer);
                    let ended = calls::Input::Attempted {
                        id: call.id,
                        target: ended.target,
                        failure,
                        sent: ended.sent,
                        now: self.driver.now(),
                        own: self.own(),
                    };
                    next = self.step_calls(ended).pop();
                    if late {
                        next = Some(calls::Output::Return(call.id));
                    }
                }
                Some(moved) = call.moves.recv() => next = Some(moved),
                // The last attempt waits for news of a worker that lives.
                () = self.driver.until(deadline), if attempts.is_empty() => {
                    return tried.answer(answer.expect("an attempt ended"));
                }
            }
        }
    }

    /// Feeds a new call to the `calls` state machine: the call, and its
    /// first attempt.
    fn begin_route(
        &self,
        route: calls::Input,
    ) -> Result<(Call<'_>, Option<calls::Output>), Failure> {
        // Nothing is told to the call before it is listed.
        let mut routed = self.routed.0.lock().expect("routed lock");
        match self.step_calls(route).pop() {
            Some(first @ calls::Output::Send { id, .. }) => {
                let (tell, moves) = mpsc::unbounded_channel();
                routed.insert(id, tell);
                let mesh = self;
                Ok((Call { mesh, id, moves }, Some(first)))
            }
            Some(calls::Output::Fail(_, f)) => Err(f),
            // Nothing went out, so it is a refusal.
            _ => Err(Failure::refused("the call was not routed")),
        }
    }

    /// The rounds from when the last attempt became due until it went out,
    /// of each call routed here that made one.
    #[cfg(test)]
    pub(crate) fn last_tries(&self) -> Vec<u64> {
        let core = self.core.lock().expect("core lock");
        core.calls.last_tries.clone()
    }

    /// Feeds `input` to the `calls` state machine, and gives its outputs.
    pub(crate) fn step_calls(&self, input: calls::Input) -> Vec<calls::Output> {
        let mut out = Vec::new();
        self.core
            .lock()
            .expect("core lock")
            .step(machines::Input::Calls(input), &mut out);
        out.into_iter()
            .filter_map(|o| match o {
                machines::Output::Calls(o) => Some(o),
                _ => None,
            })
            .collect()
    }

    /// One attempt of a routed call on `target`, this worker or another,
    /// counted in what this worker knows of `target`'s load.
    #[allow(clippy::too_many_arguments)]
    async fn attempt(
        self: &Arc<Self>,
        target: WorkerId,
        function: &str,
        args: &[Value],
        handles: Arc<[Handle]>,
        from: Origin,
        deadline: Deadline,
        repeat: bool,
    ) -> Ended {
        if target == self.me {
            let handles = handles.iter().map(Handle::duplicate).collect();
            let call =
                self.call_local(function.to_string(), args.to_vec(), handles, from, deadline);
            let answer = self.counted(target, call).await;
            return Ended {
                target,
                answer,
                sent: true,
            };
        }
        let mut sent = false;
        let presenting = from.caller.as_deref().map(Caller::presenting);
        let call = self.call_member(
            target,
            function,
            args.to_vec(),
            relay::Callables::Copies(handles),
            presenting.as_ref(),
            deadline,
            repeat,
            from.pedigree.as_ref(),
            &mut sent,
        );
        let answer = self.counted(target, call).await;
        Ended {
            target,
            answer,
            sent,
        }
    }

    /// Waits for `call` to worker `target`, and counts it in what this
    /// worker knows of `target`'s load. One that nobody waits for any more
    /// says nothing about how the worker is doing.
    pub(super) async fn counted(
        &self,
        target: WorkerId,
        call: impl Future<Output = Answer>,
    ) -> Answer {
        self.step_calls(calls::Input::Began(target));
        let mut under_way = UnderWay {
            mesh: self,
            target: Some(target),
        };
        let started = self.driver.moment();
        let answer = call.await;
        under_way.target = None;
        let ended = calls::Input::Ended {
            worker: target,
            clock: self.now(),
            took: self.driver.since(started),
            ok: !matches!(&answer, Err(f) if f.is_retryable()),
        };
        // An answer is news of a worker that lives, which a last attempt
        // may wait for.
        for moved in self.step_calls(ended) {
            self.routed.tell(moved);
        }
        answer
    }
}
