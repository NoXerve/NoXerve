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
use noxerve_placement::WorkerId;
use noxerve_placement::balance::{LoadConfig, Loads, call_pair};
use noxerve_placement::draw::DrawKey;
use noxerve_replication::effect::RequestId;

use crate::wire::{Failure, FailureKind};
use crate::worker::Health;

/// The most workers a call that may repeat is sent to.
pub(crate) const TRIES: usize = 3;

/// The workers a call without a key may go to, as the view and their
/// announced health stand when it is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidates {
    /// The other workers of the view, with their health.
    pub(crate) members: Vec<(WorkerId, Health)>,
    /// This worker and its health.
    pub(crate) me: (WorkerId, Health),
    /// The driver's measure of time, by which latency samples decay.
    pub(crate) clock: Duration,
}

/// How a call is routed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum How {
    /// By key: placement's ranking over the view, with each worker's
    /// health.
    Key(Vec<(WorkerId, Health)>),
    /// By load, among `candidates`, with this worker among them when
    /// `here` is true; the draws are at the call's `request` id.
    Any {
        /// Whether this worker may run it.
        here: bool,
        /// The call's request id.
        request: RequestId,
        /// The workers it may go to.
        candidates: Candidates,
    },
}

/// One input of the `calls` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The view changed: forget the load of workers that left it, unless
    /// calls to them are in flight.
    View(Vec<WorkerId>),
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
    /// The order in which a call with a key tries the workers of
    /// `ranked`: [`Output::Order`].
    Order(Vec<(WorkerId, Health)>),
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
        /// The workers it may go to.
        candidates: Candidates,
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
        /// For a call without a key, the workers it may go to now.
        candidates: Option<Candidates>,
    },
}

/// One output of the `calls` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// The order asked for.
    Order(Vec<WorkerId>),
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
    routes: BTreeMap<u64, Route>,
    next: u64,
}

/// The workers of `ranked`, the serving ones first, then the degraded,
/// then the draining, each part in the order of `ranked`: new keyed work
/// goes to a draining worker only when no other is left.
pub(crate) fn by_health(ranked: Vec<(WorkerId, Health)>) -> Vec<WorkerId> {
    let mut ranked = ranked;
    ranked.sort_by_key(|&(_, health)| health);
    ranked.into_iter().map(|(id, _)| id).collect()
}

/// Keeps, among `members` and `local`, only the healthiest: the serving
/// ones if any, else the degraded ones, else the draining ones.
pub(crate) fn healthiest(
    members: Vec<(WorkerId, Health)>,
    local: Option<(WorkerId, Health)>,
) -> (Vec<WorkerId>, Option<WorkerId>) {
    let Some(best) = members.iter().chain(&local).map(|&(_, h)| h).min() else {
        return (Vec::new(), None);
    };
    (
        members
            .into_iter()
            .filter(|&(_, h)| h == best)
            .map(|(w, _)| w)
            .collect(),
        local.filter(|&(_, h)| h == best).map(|(w, _)| w),
    )
}

impl Calls {
    /// The machine of a worker whose draws use `draw_key`, weighing load
    /// by `config`.
    pub(crate) fn new(draw_key: DrawKey, config: LoadConfig) -> Self {
        Self {
            draw_key,
            loads: Loads::new(config),
            routes: BTreeMap::new(),
            next: 0,
        }
    }

    fn order(&self, ranked: Vec<(WorkerId, Health)>) -> Vec<WorkerId> {
        let health: BTreeMap<WorkerId, Health> = ranked.iter().copied().collect();
        let ids: Vec<WorkerId> = ranked.iter().map(|&(w, _)| w).collect();
        let bounded = self.loads.bounded_order(&ids);
        by_health(bounded.into_iter().map(|w| (w, health[&w])).collect())
    }

    fn choose(
        &self,
        here: bool,
        tried: &[WorkerId],
        request: &RequestId,
        attempt: u32,
        candidates: Candidates,
    ) -> Option<WorkerId> {
        let me = candidates.me.0;
        let members: Vec<(WorkerId, Health)> = candidates
            .members
            .into_iter()
            .filter(|(w, _)| !tried.contains(w) && (here || *w != me))
            .collect();
        let local = (here && !tried.contains(&me)).then_some(candidates.me);
        let (members, local) = healthiest(members, local);
        let pair = call_pair(&self.draw_key, request, attempt);
        self.loads.choose(&members, local, candidates.clock, pair)
    }

    /// The next attempt of call `id`, or its end.
    fn next_attempt(&mut self, id: u64, candidates: Option<Candidates>, out: &mut Vec<Output>) {
        let Some(route) = self.routes.get(&id) else {
            return;
        };
        let attempt = route.tried.len();
        let target = match (&route.order, route.any) {
            (Some(order), _) => order.get(attempt).copied(),
            (None, Some((here, request))) => candidates
                .and_then(|c| self.choose(here, &route.tried, &request, attempt as u32, c)),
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
            Input::View(members) => self.loads.retain(|w| members.contains(&w)),
            Input::Began(worker) => self.loads.begin(worker),
            Input::Ended {
                worker,
                clock,
                took,
                ok,
            } => self.loads.end(worker, clock, took, ok),
            Input::Order(ranked) => out.push(Output::Order(self.order(ranked))),
            Input::Choose {
                here,
                tried,
                request,
                attempt,
                candidates,
            } => out.push(Output::Chosen(
                self.choose(here, &tried, &request, attempt, candidates),
            )),
            Input::Route {
                how,
                repeat,
                deadline,
                now: _,
            } => {
                self.next += 1;
                let id = self.next;
                let (order, any, candidates, last) = match how {
                    How::Key(ranked) => (
                        Some(self.order(ranked)),
                        None,
                        None,
                        "no worker in the view",
                    ),
                    How::Any {
                        here,
                        request,
                        candidates,
                    } => (
                        None,
                        Some((here, request)),
                        Some(candidates),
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
                self.next_attempt(id, candidates, out);
            }
            Input::Attempted {
                id,
                failure,
                now,
                candidates,
            } => {
                let Some(route) = self.routes.get_mut(&id) else {
                    return;
                };
                let more = route.tried.len() < route.tries;
                match failure {
                    Some(f) if f.is_retryable() && more && now < route.deadline => {
                        route.last = f;
                        self.next_attempt(id, candidates, out);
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
mod tests {
    use super::*;
    use noxerve_machine::law;

    fn calls() -> Calls {
        Calls::new(DrawKey::derive(b"calls"), LoadConfig::default())
    }

    fn serving(ids: &[WorkerId]) -> Vec<(WorkerId, Health)> {
        ids.iter().map(|&w| (w, Health::Serving)).collect()
    }

    fn candidates() -> Candidates {
        Candidates {
            members: serving(&[2, 3, 4, 5]),
            me: (1, Health::Serving),
            clock: Duration::ZERO,
        }
    }

    fn unavailable() -> Failure {
        Failure::new(FailureKind::Unavailable, "no answer")
    }

    #[test]
    fn a_call_that_may_repeat_tries_the_next_worker_in_rank_up_to_three() {
        let mut c = calls();
        let mut out = Vec::new();
        let route = |repeat| Input::Route {
            how: How::Key(serving(&[4, 2, 3, 5])),
            repeat,
            deadline: 100,
            now: 0,
        };
        c.step(route(true), &mut out);
        let attempted = |id| Input::Attempted {
            id,
            failure: Some(unavailable()),
            now: 1,
            candidates: None,
        };
        c.step(attempted(1), &mut out);
        c.step(attempted(1), &mut out);
        c.step(attempted(1), &mut out);
        assert_eq!(
            out,
            [
                Output::Send {
                    id: 1,
                    target: 4,
                    more: true
                },
                Output::Send {
                    id: 1,
                    target: 2,
                    more: true
                },
                Output::Send {
                    id: 1,
                    target: 3,
                    more: false
                },
                Output::Return(1),
            ]
        );
        // A `once` function goes to one worker, and its failure is the
        // answer.
        out.clear();
        c.step(route(false), &mut out);
        c.step(attempted(2), &mut out);
        assert_eq!(
            out,
            [
                Output::Send {
                    id: 2,
                    target: 4,
                    more: false
                },
                Output::Return(2)
            ]
        );
    }

    #[test]
    fn a_retry_stops_at_the_deadline_and_a_draining_worker_goes_last() {
        let mut c = calls();
        let mut out = Vec::new();
        c.step(
            Input::Route {
                how: How::Key(vec![(4, Health::Draining), (2, Health::Serving)]),
                repeat: true,
                deadline: 10,
                now: 0,
            },
            &mut out,
        );
        c.step(
            Input::Attempted {
                id: 1,
                failure: Some(unavailable()),
                now: 10,
                candidates: None,
            },
            &mut out,
        );
        assert_eq!(
            out,
            [
                Output::Send {
                    id: 1,
                    target: 2,
                    more: true
                },
                Output::Return(1)
            ]
        );
    }

    #[test]
    fn a_call_without_a_key_never_tries_a_worker_twice() {
        let mut c = calls();
        let mut out = Vec::new();
        c.step(
            Input::Route {
                how: How::Any {
                    here: false,
                    request: [7; 16],
                    candidates: candidates(),
                },
                repeat: true,
                deadline: 100,
                now: 0,
            },
            &mut out,
        );
        for _ in 0..2 {
            c.step(
                Input::Attempted {
                    id: 1,
                    failure: Some(unavailable()),
                    now: 1,
                    candidates: Some(candidates()),
                },
                &mut out,
            );
        }
        let targets: Vec<WorkerId> = out
            .iter()
            .filter_map(|o| match o {
                Output::Send { target, .. } => Some(*target),
                _ => None,
            })
            .collect();
        assert_eq!(targets.len(), 3);
        assert!(!targets.contains(&1));
        let mut unique = targets.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 3, "{targets:?}");
    }

    #[test]
    fn the_calls_machine_obeys_the_laws_of_state_machines() {
        let mut x = 5u64;
        let mut inputs = Vec::new();
        for now in 0..300u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            let w = 1 + (x >> 61) % 5;
            inputs.push(match (x >> 40) % 6 {
                0 => Input::Began(w),
                1 => Input::Ended {
                    worker: w,
                    clock: Duration::from_millis(now),
                    took: Duration::from_millis((x >> 20) % 50),
                    ok: (x >> 10).is_multiple_of(2),
                },
                2 => Input::Route {
                    how: if (x >> 30).is_multiple_of(2) {
                        How::Key(serving(&[2, 3, 4]))
                    } else {
                        How::Any {
                            here: true,
                            request: [(x >> 50) as u8; 16],
                            candidates: candidates(),
                        }
                    },
                    repeat: (x >> 33).is_multiple_of(2),
                    deadline: now + 20,
                    now,
                },
                3 => Input::Order(serving(&[5, 4, 3, 2])),
                _ => Input::Attempted {
                    id: 1 + (x >> 45) % 8,
                    failure: (x >> 35).is_multiple_of(2).then(unavailable),
                    now,
                    candidates: Some(candidates()),
                },
            });
        }
        law::determinism(calls, &inputs).unwrap();
        law::whole_state(calls(), &inputs).unwrap();
    }
}
