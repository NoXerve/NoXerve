//! The `calls` state machine: which worker runs a call, and its attempts
//! and retries by the callee's law.
//!
//! It keeps what the worker knows of the load of each worker (calls in
//! flight, and latency samples the driver measures and gives it), and the
//! calls it routes, by number. A call with a key goes to the workers in
//! placement's ranking, the first within the load bound first; a call
//! without one to a choice by two draws among the workers not tried yet.
//! Only a function that may repeat is tried again, on the next worker,
//! after a failure with `unavailable` or `timeout`, up to three workers in
//! all, while the deadline allows (protocol.md, section 9.3). Every input
//! that bears on a deadline carries the pacer's tick it came at.

use std::collections::BTreeMap;
use std::time::Duration;

use noxerve_machine::Machine;
use noxerve_placement::balance::{LoadConfig, Loads, call_pair};
use noxerve_placement::draw::DrawKey;
use noxerve_placement::{View, WorkerId};
use noxerve_replication::effect::RequestId;

use crate::wire::{Failure, FailureKind};
use crate::worker::Health;

/// The most workers a call that may repeat is sent to.
pub(crate) const TRIES: usize = 3;

/// This worker as it stands when a worker is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Own {
    /// This worker and its health.
    pub(crate) me: (WorkerId, Health),
    /// The driver's measure of time, by which latency samples decay.
    pub(crate) clock: Duration,
}

/// How a call is routed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum How {
    /// By key: to these workers, the first of [`Output::Order`].
    Key(Vec<WorkerId>),
    /// By load, among the workers of the view, with this worker among them
    /// when `here` is true, at the draws of `request`.
    Any {
        /// Whether this worker may run it.
        here: bool,
        /// The call's request id.
        request: RequestId,
        /// This worker.
        own: Own,
    },
}

/// One input of the `calls` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The view, or what its members announce, changed: forget the load of
    /// workers that left, unless calls to them are in flight.
    View {
        /// The view.
        view: View,
        /// The other members that do not serve as usual, by id.
        unwell: Vec<(WorkerId, Health)>,
    },
    /// A call to `worker` began.
    Began(WorkerId),
    /// A call to `worker` ended, at `clock`, after `took`; `ok` unless it
    /// failed with `unavailable` or `timeout`.
    Ended {
        /// The worker.
        worker: WorkerId,
        /// The driver's measure of time.
        clock: Duration,
        /// How long the call took.
        took: Duration,
        /// Whether it did not fail with `unavailable` or `timeout`.
        ok: bool,
    },
    /// The first workers a call with a key tries: [`Output::Order`].
    Order {
        /// The view ranked.
        view: View,
        /// Whether this worker may run it.
        here: bool,
        /// The beginning of placement's ranking of the view, without this
        /// worker unless `here`; or all of it.
        top: Vec<WorkerId>,
        /// How many workers it may try.
        few: usize,
        /// This worker.
        own: Own,
    },
    /// The choice for attempt `attempt` of the call `request` without a
    /// key: [`Output::Chosen`].
    Choose {
        /// Whether this worker may run it.
        here: bool,
        /// The workers tried already.
        tried: Vec<WorkerId>,
        /// The call's request id.
        request: RequestId,
        /// The attempt.
        attempt: u32,
        /// This worker.
        own: Own,
    },
    /// Route a call: it takes the next number, and gives its first
    /// attempt.
    Route {
        /// How.
        how: How,
        /// Whether the function may repeat.
        repeat: bool,
        /// The tick at which its deadline passes.
        deadline: u64,
        /// The tick now.
        now: u64,
    },
    /// The attempt of call `id` ended: with an answer to give the caller
    /// (`None`), or with a failure.
    Attempted {
        /// The call.
        id: u64,
        /// The failure, if it failed.
        failure: Option<Failure>,
        /// The tick now.
        now: u64,
        /// For a call without a key, this worker now.
        own: Option<Own>,
    },
}

/// One output of the `calls` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The order asked for; `None` if it depends on workers further down
    /// the ranking than it was given.
    Order(Option<Vec<WorkerId>>),
    /// The choice asked for.
    Chosen(Option<WorkerId>),
    /// Call `id`: send its next attempt to `target`; `more` when another
    /// may follow, so that the attempt takes copies of the callables.
    Send {
        /// The call.
        id: u64,
        /// The worker.
        target: WorkerId,
        /// Whether another attempt may follow.
        more: bool,
    },
    /// Call `id` is over: answer with what its last attempt gave.
    Return(u64),
    /// Call `id` is over: answer with this failure.
    Fail(u64, Failure),
}

/// A call being routed.
#[derive(Clone, Debug)]
struct Route {
    /// The workers left to try, in order, for a call with a key.
    order: Option<Vec<WorkerId>>,
    /// For a call without a key: whether this worker may run it, and the
    /// call's request id.
    any: Option<(bool, RequestId)>,
    tried: Vec<WorkerId>,
    tries: usize,
    deadline: u64,
    last: Failure,
}

/// The `calls` state machine. See the module documentation.
#[derive(Clone, Debug)]
pub(crate) struct Calls {
    draw_key: DrawKey,
    loads: Loads,
    view: View,
    /// The other members that do not serve as usual, by id.
    unwell: Vec<(WorkerId, Health)>,
    routes: BTreeMap<u64, Route>,
    next: u64,
}

impl Calls {
    /// The machine of a worker whose draws use `draw_key`, weighing load
    /// by `config`.
    pub(crate) fn new(draw_key: DrawKey, config: LoadConfig) -> Self {
        Self {
            draw_key,
            loads: Loads::new(config),
            view: View::new(0, []),
            unwell: Vec::new(),
            routes: BTreeMap::new(),
            next: 0,
        }
    }

    /// The health of `w`, as it stands in `own` for this worker.
    fn health(&self, w: WorkerId, own: &Own) -> Health {
        if w == own.me.0 {
            return own.me.1;
        }
        let found = self.unwell.binary_search_by_key(&w, |&(w, _)| w);
        found.map_or(Health::Serving, |i| self.unwell[i].1)
    }

    /// Chooses among the workers of the view not tried yet, the healthiest
    /// of them only. Only the few left out are looked at, unless no worker
    /// left serves as usual.
    fn choose(
        &self,
        here: bool,
        tried: &[WorkerId],
        request: &RequestId,
        attempt: u32,
        own: &Own,
    ) -> Option<WorkerId> {
        let me = own.me.0;
        let mut out: Vec<WorkerId> = tried.to_vec();
        if !here && !out.contains(&me) {
            out.push(me);
        }
        let others = self.unwell.iter().copied().filter(|&(w, _)| w != me);
        let own_unwell = Some(own.me).filter(|&(_, health)| health != Health::Serving);
        let unwell: Vec<(WorkerId, Health)> = others
            .chain(own_unwell)
            .filter(|(w, _)| self.view.contains(*w) && !out.contains(w))
            .collect();
        let left =
            self.view.members().len() - out.iter().filter(|&&w| self.view.contains(w)).count();
        let pair = call_pair(&self.draw_key, request, attempt);
        let local = here.then_some(me);
        if left > unwell.len() {
            out.extend(unwell.into_iter().map(|(w, _)| w));
            return self
                .loads
                .choose_in(&self.view, &out, local, own.clock, pair);
        }
        let best = unwell.iter().map(|&(_, health)| health).min()?;
        let best = unwell.iter().filter(|&&(_, health)| health == best);
        let best: Vec<WorkerId> = best.map(|&(w, _)| w).collect();
        self.loads.choose(&best, local, own.clock, pair)
    }

    /// The next attempt of call `id`, or its end.
    fn next_attempt(&mut self, id: u64, own: Option<Own>, out: &mut Vec<Output>) {
        let Some(route) = self.routes.get(&id) else {
            return;
        };
        let attempt = route.tried.len();
        let target = match (&route.order, route.any) {
            (Some(order), _) => order.get(attempt).copied(),
            (None, Some((here, request))) => {
                own.and_then(|own| self.choose(here, &route.tried, &request, attempt as u32, &own))
            }
            (None, None) => None,
        };
        let route = self.routes.get_mut(&id).expect("the route");
        match target {
            Some(target) if attempt < route.tries => {
                route.tried.push(target);
                out.push(Output::Send {
                    id,
                    target,
                    more: attempt + 1 < route.tries,
                });
            }
            _ => {
                let last = route.last.clone();
                self.routes.remove(&id);
                out.push(Output::Fail(id, last));
            }
        }
    }
}

impl Machine for Calls {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::View { view, unwell } => {
                self.loads.retain(|w| view.contains(w));
                (self.view, self.unwell) = (view, unwell);
            }
            Input::Began(worker) => self.loads.begin(worker),
            Input::Ended {
                worker,
                clock,
                took,
                ok,
            } => self.loads.end(worker, clock, took, ok),
            Input::Order {
                view,
                here,
                top,
                few,
                own,
            } => {
                let without = (!here).then_some(own.me.0);
                let health = |w| self.health(w, &own);
                let order = self.loads.first_few(&view, without, &top, few, health);
                out.push(Output::Order(order));
            }
            Input::Choose {
                here,
                tried,
                request,
                attempt,
                own,
            } => {
                let chosen = self.choose(here, &tried, &request, attempt, &own);
                out.push(Output::Chosen(chosen));
            }
            Input::Route {
                how,
                repeat,
                deadline,
                now: _,
            } => {
                self.next += 1;
                let id = self.next;
                let (order, any, own, last) = match how {
                    How::Key(order) => (Some(order), None, None, "no worker in the view"),
                    How::Any { here, request, own } => (
                        None,
                        Some((here, request)),
                        Some(own),
                        "no other worker in the view",
                    ),
                };
                let tries = match (&order, repeat) {
                    (Some(order), true) => order.len().min(TRIES),
                    (None, true) => TRIES,
                    (_, false) => 1,
                };
                self.routes.insert(
                    id,
                    Route {
                        order,
                        any,
                        tried: Vec::new(),
                        tries,
                        deadline,
                        last: Failure::new(FailureKind::Unavailable, last),
                    },
                );
                self.next_attempt(id, own, out);
            }
            Input::Attempted {
                id,
                failure,
                now,
                own,
            } => {
                let Some(route) = self.routes.get_mut(&id) else {
                    return;
                };
                let more = route.tried.len() < route.tries;
                match failure {
                    Some(f) if f.is_retryable() && more && now < route.deadline => {
                        route.last = f;
                        self.next_attempt(id, own, out);
                    }
                    _ => {
                        self.routes.remove(&id);
                        out.push(Output::Return(id));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
