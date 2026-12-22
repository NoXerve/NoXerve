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
//! membership suspects, or any other while this worker hears nobody. It
//! makes the attempts it has left, all at once, so that it never waits for
//! a second worker to come into doubt, and the first answer is the call's.
//! The attempt on the worker in doubt goes on and may be that answer. A
//! doubt says nothing about a worker's load, and once it is over calls go
//! there as before. Workers in doubt are tried last.
//!
//! The workers next in order may be lost as well, with the first or after
//! it, and so may any worker heard before. So the last attempt goes to a
//! worker that surely lives: this one, if it may run the call, or else one
//! heard since the call last moved on, by a fresh heartbeat in a later
//! round of membership or by an answer to any call. Until there is one,
//! the last attempt waits, and is not spent on a worker that may be lost
//! too: news of one ends the wait, and the deadline the call. An
//! attempt that never went out, because no link to its worker opened, does
//! not count, and after it even a call that may not repeat goes on, for it
//! has surely not run. Every other attempt counts, whatever became of its
//! worker: a call that brings down the worker that runs it must not go
//! round the group.
//!
//! The news of a suspicion takes the longer to come round the larger the
//! group is. A call does not wait for it: membership probes the worker that
//! has not answered it for a whole round, out of turn. A worker that is
//! well may take long, so a sign of life puts the next probe off: for two
//! rounds, or for a quarter of those the call has waited. An answer to any
//! other call is such a sign, and costs nothing.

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

/// The most workers it tries, with those to which no link opens.
const PICKS: usize = 2 * TRIES;

/// This worker as it stands when a worker is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Own {
    /// This worker and its health.
    pub(crate) me: (WorkerId, Health),
    /// The driver's measure of time, by which latency samples decay.
    pub(crate) clock: Duration,
}

/// Which workers a call may go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct How {
    /// For a call with a key, the workers to try first: those of
    /// [`Output::Order`]. A call without one goes by load, among the
    /// workers of the view.
    pub(crate) order: Option<Vec<WorkerId>>,
    /// Whether this worker may run it.
    pub(crate) here: bool,
    /// The call's request id, at which its choices are drawn.
    pub(crate) request: RequestId,
    /// The number of its first attempt here: those before it are the
    /// caller's own.
    pub(crate) first: u32,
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
    /// Round `round` of membership began. It heard these members lately,
    /// each with the round its last fresh heartbeat came in.
    Round {
        /// The round that began.
        round: u64,
        /// The members heard lately, and when.
        heard: Vec<(WorkerId, u64)>,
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
    /// Route a call: it takes the next number, and gives its first
    /// attempt.
    Route {
        /// Which workers it may go to.
        how: How,
        /// This worker.
        own: Own,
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
        /// Whether it went out: not if no link to the worker opened.
        sent: bool,
        /// The tick now.
        now: u64,
        /// This worker.
        own: Own,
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
    /// Call `id`: send its next attempt to `target`, besides those under
    /// way. Another may follow, so it takes copies of the callables.
    Send {
        /// The call.
        id: u64,
        /// The worker.
        target: WorkerId,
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
    how: How,
    /// This worker, as it stood when the call last ended an attempt.
    own: Own,
    /// The attempts that went out, or are about to.
    sent: usize,
    /// The rounds that began while the newest attempts were under way.
    rounds: u32,
    /// The least of these `rounds` at which the workers it waits for are
    /// checked on.
    check: u32,
    /// The workers tried, in order: only the last one's failure, or a
    /// doubt about it, makes the call go on.
    tried: Vec<WorkerId>,
    /// Those of them whose attempts are under way.
    open: Vec<WorkerId>,
    tries: usize,
    deadline: u64,
    /// When the call last moved on to another worker: the round of
    /// membership under way, and the answers counted. Only a worker heard
    /// after it takes the last attempt.
    since: (u64, u64),
    /// Whether its last attempt waits for news of a worker that lives.
    waits: bool,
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
    /// The round of membership under way.
    round: u64,
    /// The members heard lately, with the round each was heard in.
    heard: BTreeMap<WorkerId, u64>,
    /// The workers that answered a call since the last round began.
    answered: BTreeSet<WorkerId>,
    /// The answers to calls counted.
    answers: u64,
    /// The count at each worker's last answer.
    answered_at: BTreeMap<WorkerId, u64>,
    routes: BTreeMap<u64, Route>,
    next: u64,
    /// For each last attempt that went out after its call moved on, the
    /// rounds of membership from then.
    #[cfg(test)]
    pub(crate) last_tries: Vec<u64>,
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
            round: 0,
            heard: BTreeMap::new(),
            answered: BTreeSet::new(),
            answers: 0,
            answered_at: BTreeMap::new(),
            routes: BTreeMap::new(),
            next: 0,
            #[cfg(test)]
            last_tries: Vec::new(),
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
        if route.sent >= route.tries || route.tried.len() >= PICKS {
            return None;
        }
        // The last goes only to a worker that surely lives, or waits.
        let sure = Self::is_last(route).then(|| self.sure(route));
        if let Some(sure) = sure {
            return sure;
        }
        let mut order = route.how.order.iter().flatten().copied();
        // Only those out of doubt: rather any other than one of the key's
        // workers that may be lost.
        let ranked = order
            .find(|w| self.view.contains(*w) && !self.is_doubted(*w) && !route.tried.contains(w));
        ranked.or_else(|| {
            let how = &route.how;
            self.choose(
                how.here,
                &route.tried,
                &how.request,
                how.first + route.tried.len() as u32,
                &route.own,
            )
        })
    }

    /// Whether the next attempt of call `route` is its last.
    fn is_last(route: &Route) -> bool {
        (route.tries > 1 && route.sent + 1 == route.tries) || route.tried.len() + 1 == PICKS
    }

    /// A worker that surely lives and that call `route` has not tried: this
    /// one, if it may run the call, or else one heard since the call last
    /// moved on, by load.
    fn sure(&self, route: &Route) -> Option<WorkerId> {
        let me = route.own.me.0;
        if route.how.here && !route.tried.contains(&me) {
            return Some(me);
        }
        let (round, answers) = route.since;
        let since = |w: &WorkerId| {
            self.heard.get(w).is_some_and(|&r| r > round)
                || self.answered_at.get(w).is_some_and(|&a| a > answers)
        };
        let lives = |w: &WorkerId| {
            *w != me && self.view.contains(*w) && !self.is_doubted(*w) && !route.tried.contains(w)
        };
        let heard: BTreeSet<WorkerId> = (self.heard.keys().chain(self.answered_at.keys()))
            .filter(|w| lives(w) && since(w))
            .copied()
            .collect();
        let heard = || heard.iter().copied();
        let best = heard().map(|w| self.health(w, &route.own)).min()?;
        let well = |&w: &WorkerId| self.health(w, &route.own) == best;
        let best: Vec<WorkerId> = heard().filter(well).collect();
        let attempt = route.how.first + route.tried.len() as u32;
        let pair = call_pair(&self.draw_key, &route.how.request, attempt);
        self.loads.choose(&best, None, route.own.clock, pair)
    }

    /// Whether the last attempt of call `route` waits for news of a worker
    /// that lives: there is a worker it may still go to, and none was heard
    /// since the call last moved on.
    fn waits_for_news(&self, route: &Route) -> bool {
        let me = route.own.me.0;
        let left = || (self.view.members().iter()).any(|&w| w != me && !route.tried.contains(&w));
        route.sent < route.tries
            && route.tried.len() < PICKS
            && Self::is_last(route)
            && self.next_target(route).is_none()
            && left()
    }

    /// Sends the next attempt of call `id`, if a worker is left for it.
    fn next_attempt(&mut self, id: u64, out: &mut Vec<Output>) -> bool {
        let (round, answers) = (self.round, self.answers);
        if let Some(route) = self.routes.get_mut(&id)
            && !route.tried.is_empty()
            && !Self::is_last(route)
        {
            route.since = (round, answers);
        }
        let next = self.routes.get(&id).and_then(|r| self.next_target(r));
        let (Some(target), Some(route)) = (next, self.routes.get_mut(&id)) else {
            return false;
        };
        #[cfg(test)]
        if Self::is_last(route) && !route.tried.is_empty() {
            self.last_tries.push(self.round - route.since.0);
        }
        // The first round that begins was under way for a part only.
        (route.rounds, route.check) = (0, 2);
        route.sent += 1;
        route.waits = false;
        route.tried.push(target);
        route.open.push(target);
        out.push(Output::Send { id, target });
        true
    }

    /// Whether call `route` waits for nobody but workers in doubt or out of
    /// the view.
    fn waits_in_doubt(&self, route: &Route) -> bool {
        let gone = |w| w != route.own.me.0 && !self.view.contains(w);
        (route.open.iter()).all(|&w| self.is_doubted(w) || gone(w))
    }

    /// Moves every call on that [waits in doubt](Self::waits_in_doubt). It
    /// has lost time to one worker already, and must not lose as much to
    /// the next: it makes the attempts it has left at once, but for those
    /// at workers in doubt.
    fn move_on(&mut self, out: &mut Vec<Output>) {
        let waiting = (self.routes.iter()).filter(|(_, r)| r.waits || self.waits_in_doubt(r));
        let waiting: Vec<u64> = waiting.map(|(&id, _)| id).collect();
        for id in waiting {
            let well = |c: &Self| {
                let next = c.next_target(&c.routes[&id]);
                next.is_some_and(|w| !c.is_doubted(w))
            };
            while well(self) && self.next_attempt(id, out) {}
            let waits = self.waits_for_news(&self.routes[&id]);
            self.routes.get_mut(&id).expect("the route").waits = waits;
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
                self.answered_at.retain(|&w, _| view.contains(w));
                (self.view, self.unwell) = (view, unwell);
                self.move_on(out);
            }
            Input::Doubted(doubted) => {
                self.doubted = doubted;
                if !self.doubted.is_empty() {
                    self.move_on(out);
                }
            }
            Input::Round { round, heard } => {
                self.round = round;
                self.heard = heard.into_iter().collect();
                let mut overdue = BTreeSet::new();
                for route in self.routes.values_mut() {
                    route.rounds = route.rounds.saturating_add(1);
                    // Only a call that can go elsewhere has use for it.
                    if route.rounds < route.check || route.sent >= route.tries {
                        continue;
                    }
                    let lives = |w| self.heard.contains_key(w) || self.answered.contains(w);
                    if route.open.iter().all(lives) {
                        route.check = route.rounds + (route.rounds / 4).max(2);
                    }
                    overdue.extend(route.open.iter().filter(|w| !lives(w)));
                }
                self.answered.clear();
                let well = overdue.into_iter().filter(|&w| !self.is_doubted(w));
                out.extend(well.map(Output::CheckOn));
                self.move_on(out);
            }
            Input::Began(worker) => self.loads.begin(worker),
            Input::Ended {
                worker,
                clock,
                took,
                ok,
            } => {
                self.loads.end(worker, clock, took, ok);
                if ok {
                    self.answered.insert(worker);
                    self.answers += 1;
                    self.answered_at.insert(worker, self.answers);
                    self.move_on(out);
                }
            }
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
            Input::Route {
                how,
                own,
                repeat,
                deadline,
                now: _,
            } => {
                self.next += 1;
                let id = self.next;
                let last = match how.here {
                    true => "no worker in the view",
                    false => "no other worker in the view",
                };
                self.routes.insert(
                    id,
                    Route {
                        how,
                        own,
                        sent: 0,
                        rounds: 0,
                        check: 0,
                        tried: Vec::new(),
                        open: Vec::new(),
                        tries: if repeat { TRIES } else { 1 },
                        deadline,
                        since: (self.round, self.answers),
                        waits: false,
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
                sent,
                now,
                own,
            } => {
                let Some(route) = self.routes.get_mut(&id) else {
                    return;
                };
                route.open.retain(|&w| w != target);
                route.own = own;
                route.sent -= usize::from(!sent);
                // Whatever kept it here, it says nothing of other workers.
                let passes = failure.as_ref().is_some_and(|f| !sent || f.is_retryable());
                if passes {
                    self.heard.remove(&target);
                    self.answered_at.remove(&target);
                }
                let more = passes && now < route.deadline;
                // Another attempt may still answer, unless it is in doubt.
                let stuck = self.waits_in_doubt(&self.routes[&id]);
                let again = more && stuck && self.next_attempt(id, out);
                let route = &self.routes[&id];
                let waits = passes && !route.open.is_empty();
                let news = more && stuck && !again && self.waits_for_news(route);
                if news {
                    self.routes.get_mut(&id).expect("the route").waits = true;
                }
                if !again && !waits && !news {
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
