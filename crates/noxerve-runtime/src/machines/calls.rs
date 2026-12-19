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
//!
//! Such a call does not wait for a worker that is in doubt: one that
//! membership suspects, or any other while this worker hears nobody. The
//! workers it may still try are asked as well, all at once, so that it never
//! waits for a second worker to come into doubt, and the first answer is
//! the call's. The attempt on the worker in doubt goes on and may be that
//! answer. A doubt says nothing about a worker's load, and once it is over
//! calls go there as before. Workers in doubt are tried last.
//!
//! The news of a suspicion takes the longer to come round the larger the
//! group is. A call does not wait for it: membership probes the worker that
//! has not answered it for a whole round.

use std::collections::{BTreeMap, BTreeSet};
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
    /// The members that are in doubt now, by id: calls that may repeat and
    /// wait for one of them move on.
    Doubted(Vec<WorkerId>),
    /// A round of membership began.
    Round,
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
    /// Nobody waits any more for a call to `worker` that began.
    Abandoned(WorkerId),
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
    /// The attempt of call `id` on `target` ended: with an answer to give
    /// the caller (`None`), or with a failure.
    Attempted {
        /// The call.
        id: u64,
        /// The worker it was sent to.
        target: WorkerId,
        /// The failure, if it failed.
        failure: Option<Failure>,
        /// The tick now.
        now: u64,
        /// For a call without a key, this worker now.
        own: Option<Own>,
    },
    /// Nobody waits for call `id` any more.
    Dropped(u64),
}

/// One output of the `calls` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Have membership probe this worker: a call waits for it.
    CheckOn(WorkerId),
    /// The order asked for; `None` if it depends on workers further down
    /// the ranking than it was given.
    Order(Option<Vec<WorkerId>>),
    /// The choice asked for.
    Chosen(Option<WorkerId>),
    /// Call `id`: send its next attempt to `target`, besides those under
    /// way; `more` when another may follow, so that the attempt takes
    /// copies of the callables.
    Send {
        /// The call.
        id: u64,
        /// The worker.
        target: WorkerId,
        /// Whether another attempt may follow.
        more: bool,
    },
    /// Call `id` is over: answer with what the attempt that ended last
    /// gave.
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
    /// This worker, as it stood when the call last asked for a choice.
    own: Option<Own>,
    /// The rounds that began while the newest attempts were under way.
    rounds: u32,
    /// The workers tried, in order: only the last one's failure, or a
    /// doubt about it, makes the call go on.
    tried: Vec<WorkerId>,
    /// Those of them whose attempts are under way.
    open: Vec<WorkerId>,
    tries: usize,
    deadline: u64,
    /// What the caller gets if no worker can be tried at all.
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
    /// The members in doubt, by id.
    doubted: Vec<WorkerId>,
    routes: BTreeMap<u64, Route>,
    next: u64,
}

/// Whether a worker is in doubt, and its health.
type Standing = (bool, Health);

impl Calls {
    /// The machine of a worker whose draws use `draw_key`, weighing load
    /// by `config`.
    pub(crate) fn new(draw_key: DrawKey, config: LoadConfig) -> Self {
        Self {
            draw_key,
            loads: Loads::new(config),
            view: View::new(0, []),
            unwell: Vec::new(),
            doubted: Vec::new(),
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

    /// The members in doubt, by id, as last heard.
    pub(crate) fn doubted(&self) -> &[WorkerId] {
        &self.doubted
    }

    fn is_doubted(&self, w: WorkerId) -> bool {
        self.doubted.binary_search(&w).is_ok()
    }

    /// Where `w` stands in the order to try workers in: whether it is
    /// in doubt, then its health. The lowest goes first.
    fn standing(&self, w: WorkerId, own: &Own) -> Standing {
        (self.is_doubted(w), self.health(w, own))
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
        let ids = self.unwell.iter().map(|&(w, _)| w);
        let mut ids: Vec<WorkerId> = ids.chain(self.doubted.iter().copied()).collect();
        ids.push(me);
        ids.sort_unstable();
        ids.dedup();
        let unwell: Vec<(WorkerId, Standing)> = (ids.into_iter())
            .filter(|w| self.view.contains(*w) && !out.contains(w))
            .map(|w| (w, self.standing(w, own)))
            .filter(|&(_, standing)| standing != Standing::default())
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
        let best = unwell.iter().map(|&(_, standing)| standing).min()?;
        let best = unwell.iter().filter(|&&(_, standing)| standing == best);
        let best: Vec<WorkerId> = best.map(|&(w, _)| w).collect();
        self.loads.choose(&best, local, own.clock, pair)
    }

    /// The worker that call `route` tries next: not one it tried, and a
    /// one in doubt only if no other is left.
    fn next_target(&self, route: &Route) -> Option<WorkerId> {
        if route.tried.len() >= route.tries {
            return None;
        }
        match (&route.order, route.any, &route.own) {
            (Some(order), ..) => (order.iter().copied())
                .filter(|w| !route.tried.contains(w))
                .min_by_key(|&w| self.is_doubted(w)),
            (None, Some((here, request)), Some(own)) => {
                let attempt = route.tried.len() as u32;
                self.choose(here, &route.tried, &request, attempt, own)
            }
            _ => None,
        }
    }

    /// Sends the next attempt of call `id`, if a worker is left for it.
    fn next_attempt(&mut self, id: u64, out: &mut Vec<Output>) -> bool {
        let next = self.routes.get(&id).and_then(|r| self.next_target(r));
        let (Some(target), Some(route)) = (next, self.routes.get_mut(&id)) else {
            return false;
        };
        route.rounds = 0;
        route.tried.push(target);
        route.open.push(target);
        out.push(Output::Send {
            id,
            target,
            more: route.tried.len() < route.tries,
        });
        true
    }

    /// Whether call `route` waits for nobody but workers in doubt.
    fn waits_in_doubt(&self, route: &Route) -> bool {
        route.open.iter().all(|&w| self.is_doubted(w))
    }

    /// Moves every call on that waits for nobody but workers in doubt. It
    /// has lost time to one worker already, and must not lose as much to
    /// the next: it goes to all the workers at once that it may still try,
    /// but for those in doubt.
    fn move_on(&mut self, out: &mut Vec<Output>) {
        let waiting = self.routes.iter().filter(|(_, r)| self.waits_in_doubt(r));
        let waiting: Vec<u64> = waiting.map(|(&id, _)| id).collect();
        for id in waiting {
            let well = |c: &Self| {
                let next = c.next_target(&c.routes[&id]);
                next.is_some_and(|w| !c.is_doubted(w))
            };
            while well(self) && self.next_attempt(id, out) {}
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
            Input::Doubted(doubted) => {
                self.doubted = doubted;
                if !self.doubted.is_empty() {
                    self.move_on(out);
                }
            }
            Input::Round => {
                let mut overdue = BTreeSet::new();
                for route in self.routes.values_mut() {
                    route.rounds = route.rounds.saturating_add(1);
                    // Only a call that can go elsewhere has use for it. The
                    // first round that began was under way for a part only.
                    if route.rounds > 1 && route.tried.len() < route.tries {
                        overdue.extend(&route.open);
                    }
                }
                let well = overdue.into_iter().filter(|&w| !self.is_doubted(w));
                out.extend(well.map(Output::CheckOn));
            }
            Input::Began(worker) => self.loads.begin(worker),
            Input::Ended {
                worker,
                clock,
                took,
                ok,
            } => self.loads.end(worker, clock, took, ok),
            Input::Abandoned(worker) => self.loads.abandon(worker),
            Input::Order {
                view,
                here,
                top,
                few,
                own,
            } => {
                let without = (!here).then_some(own.me.0);
                let standing = |w| self.standing(w, &own);
                let order = self.loads.first_few(&view, without, &top, few, standing);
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
                        own,
                        rounds: 0,
                        tried: Vec::new(),
                        open: Vec::new(),
                        tries,
                        deadline,
                        last: Failure::new(FailureKind::Unavailable, last),
                    },
                );
                if !self.next_attempt(id, out) {
                    let route = self.routes.remove(&id).expect("the route");
                    out.push(Output::Fail(id, route.last));
                }
            }
            Input::Attempted {
                id,
                target,
                failure,
                now,
                own,
            } => {
                let Some(route) = self.routes.get_mut(&id) else {
                    return;
                };
                route.open.retain(|&w| w != target);
                route.own = own.or(route.own.take());
                let passes = failure.as_ref().is_some_and(Failure::is_retryable);
                let more = passes && now < route.deadline;
                // Another attempt may still answer, unless it is in doubt.
                let stuck = self.waits_in_doubt(&self.routes[&id]);
                let sent = more && stuck && self.next_attempt(id, out);
                let waits = passes && self.routes.get(&id).is_some_and(|r| !r.open.is_empty());
                if !sent && !waits {
                    self.routes.remove(&id);
                    out.push(Output::Return(id));
                }
            }
            Input::Dropped(id) => {
                self.routes.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
