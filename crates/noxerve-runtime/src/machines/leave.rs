//! The `leave` state machine: who holds the maps of a worker that leaves.
//!
//! A map write is told done once the worker that took it holds it, so a
//! worker that leaves may be the only one with some entries. Once it takes
//! no more writes, it asks workers that stay whether they hold what it
//! holds, map by map:
//!
//! - It **asks**, and the other answers with the digest of its copy. If
//!   every bucket in which the leaver has entries is equal, the other holds
//!   them. If not, the leaver **tells** it the entries of the buckets that
//!   differ and asks again on the same link. Links keep order, so the next
//!   answer says that the other has merged them.
//! - A worker that leaves too says so and counts for nothing: two workers
//!   that leave at once never take each other for the one that stays.
//! - A worker whose link closes, or to which no link opens, is asked again
//!   after [`REST_TICKS`], [`TRIES`] times in all; meanwhile the next one is
//!   asked.
//!
//! The leave is **over** once one worker holds every map, or once no worker
//! is left to ask: none is in the view, each said that it leaves, or every
//! try to reach each of them failed. A worker whose join is still under way
//! has no one in its view yet: it waits for the join, for [`TRIES`] requests
//! to each address. No duration decides it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

/// How often a worker is tried whose link closes or does not open.
pub(crate) const TRIES: u32 = 3;

/// The ticks before such a worker is tried again: the links machine
/// refuses an address that failed for that long.
pub(crate) const REST_TICKS: u64 = super::links::BACKOFF_TICKS;

/// One input to the `leave` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// The worker takes no more writes: find a worker for what it holds.
    Start {
        /// The maps that hold entries.
        maps: BTreeSet<String>,
        /// The other workers known, the first to ask first.
        workers: Vec<WorkerId>,
        /// How many to ask at once, at least 1.
        width: usize,
    },
    /// A tick of the pacer.
    Tick,
    /// This worker answered for this map; `equal`: its digest shows that
    /// it holds every entry.
    Answer {
        /// Who.
        from: WorkerId,
        /// The map.
        map: String,
        /// Whether its copy lacks nothing.
        equal: bool,
    },
    /// This worker leaves too.
    Leaves(WorkerId),
    /// The link to this worker closed, or none opened.
    Lost(WorkerId),
    /// This worker left the view.
    Gone(WorkerId),
    /// This worker entered the view.
    Joined(WorkerId),
    /// The worker joins a group, through this many addresses.
    Joining(usize),
    /// The join sends a request to one of them.
    AsksToJoin,
    /// The join is done: the members are in the view.
    InGroup,
}

/// One output of the `leave` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Ask this worker whether it holds this map.
    Ask(WorkerId, String),
    /// Send this worker the entries of this map it lacks, then ask again,
    /// on the link it answered on.
    Tell(WorkerId, String),
    /// Nothing more to ask: this worker holds every map, or no worker does.
    /// Comes once.
    Over(Option<WorkerId>),
}

/// What a worker that was asked has shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Asked {
    /// The maps it holds.
    holds: BTreeSet<String>,
    /// The maps it was told the entries of, and asked about again.
    told: BTreeSet<String>,
}

/// The `leave` state machine. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Leave {
    /// Started, and not over.
    running: bool,
    maps: BTreeSet<String>,
    width: usize,
    /// Ticks since the start.
    now: u64,
    /// Not asked yet, in order.
    next: VecDeque<WorkerId>,
    asked: BTreeMap<WorkerId, Asked>,
    /// Tried without success, with the tick to try them again at.
    resting: BTreeMap<WorkerId, u64>,
    /// How often each worker was tried.
    tries: BTreeMap<WorkerId, u32>,
    /// While the worker joins a group: how many requests a leave still
    /// waits for.
    joining: Option<usize>,
}

impl Leave {
    fn over(&mut self, holder: Option<WorkerId>, out: &mut Vec<Output>) {
        self.running = false;
        self.next.clear();
        self.asked.clear();
        self.resting.clear();
        out.push(Output::Over(holder));
    }

    /// Asks the next workers, up to `width` at once. With nobody asked and
    /// nobody left to ask, the leave is over.
    fn ask(&mut self, out: &mut Vec<Output>) {
        while self.asked.len() < self.width {
            let Some(to) = self.next.pop_front() else {
                break;
            };
            *self.tries.entry(to).or_default() += 1;
            self.asked.insert(to, Asked::default());
            out.extend(self.maps.iter().map(|m| Output::Ask(to, m.clone())));
        }
        if self.asked.is_empty() && self.resting.is_empty() && self.joining.is_none() {
            self.over(None, out);
        }
    }

    fn forget(&mut self, id: WorkerId) {
        self.next.retain(|&w| w != id);
        self.asked.remove(&id);
        self.resting.remove(&id);
    }
}

impl Machine for Leave {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        if let Input::Start {
            maps,
            workers,
            width,
        } = input
        {
            *self = Self {
                running: true,
                maps,
                width: width.max(1),
                next: workers.into(),
                joining: self.joining,
                ..Self::default()
            };
            self.ask(out);
            return;
        }
        match input {
            Input::Joining(addrs) => self.joining = Some(addrs * TRIES as usize),
            Input::InGroup => self.joining = None,
            _ => {}
        }
        if !self.running {
            return;
        }
        match input {
            Input::Start { .. } | Input::Joining(_) => {}
            Input::InGroup => self.ask(out),
            Input::AsksToJoin => {
                self.joining = self.joining.and_then(|left| left.checked_sub(1));
                self.ask(out);
            }
            Input::Tick => {
                self.now += 1;
                let due = |&(_, &at): &(&WorkerId, &u64)| at <= self.now;
                let again: Vec<WorkerId> =
                    self.resting.iter().filter(due).map(|(&w, _)| w).collect();
                for w in again {
                    self.resting.remove(&w);
                    self.next.push_back(w);
                }
                self.ask(out);
            }
            Input::Answer { from, map, equal } => {
                let Some(asked) = self.asked.get_mut(&from) else {
                    return;
                };
                if !equal && asked.told.insert(map.clone()) {
                    out.push(Output::Tell(from, map));
                    return;
                }
                asked.holds.insert(map);
                if asked.holds.is_superset(&self.maps) {
                    self.over(Some(from), out);
                }
            }
            Input::Leaves(id) | Input::Gone(id) => {
                self.forget(id);
                self.ask(out);
            }
            Input::Lost(id) => {
                if self.asked.remove(&id).is_none() {
                    return;
                }
                if self.tries.get(&id).is_some_and(|&n| n < TRIES) {
                    self.resting.insert(id, self.now + REST_TICKS);
                }
                self.ask(out);
            }
            Input::Joined(id) => {
                let known = self.next.contains(&id)
                    || self.asked.contains_key(&id)
                    || self.resting.contains_key(&id);
                if !known {
                    self.tries.remove(&id);
                    self.next.push_back(id);
                }
                self.ask(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::law;

    fn start(maps: &[&str], workers: &[WorkerId], width: usize) -> (Leave, Vec<Output>) {
        let mut m = Leave::default();
        let out = step(
            &mut m,
            Input::Start {
                maps: maps.iter().map(|m| (*m).to_string()).collect(),
                workers: workers.to_vec(),
                width,
            },
        );
        (m, out)
    }

    fn step(m: &mut Leave, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        m.step(input, &mut out);
        out
    }

    fn answer(from: WorkerId, map: &str, equal: bool) -> Input {
        Input::Answer {
            from,
            map: map.into(),
            equal,
        }
    }

    fn ask(to: WorkerId) -> Output {
        Output::Ask(to, "a".into())
    }

    #[test]
    fn one_worker_that_holds_every_map_ends_the_leave() {
        let (mut m, out) = start(&["a", "b"], &[2, 3], 1);
        assert_eq!(out, [ask(2), Output::Ask(2, "b".into())]);
        assert_eq!(step(&mut m, answer(2, "a", true)), []);
        // It lacks entries of `b`: the answer after they were sent counts.
        let tell = Output::Tell(2, "b".into());
        assert_eq!(step(&mut m, answer(2, "b", false)), [tell]);
        assert_eq!(step(&mut m, answer(2, "b", false)), [Output::Over(Some(2))]);
        assert_eq!(step(&mut m, Input::Tick), []);
    }

    #[test]
    fn two_workers_that_hold_one_map_each_are_not_one_that_holds_both() {
        let (mut m, _) = start(&["a", "b"], &[2, 3], 2);
        assert_eq!(step(&mut m, answer(2, "a", true)), []);
        assert_eq!(step(&mut m, answer(3, "b", true)), []);
        assert_eq!(step(&mut m, Input::Leaves(2)), []);
        assert_eq!(step(&mut m, answer(3, "a", true)), [Output::Over(Some(3))]);
    }

    #[test]
    fn a_worker_that_leaves_too_counts_for_nothing() {
        let (mut m, _) = start(&["a"], &[2, 3], 1);
        assert_eq!(step(&mut m, Input::Leaves(2)), [ask(3)]);
        assert_eq!(step(&mut m, answer(2, "a", true)), []);
        assert_eq!(step(&mut m, Input::Gone(3)), [Output::Over(None)]);
    }

    #[test]
    fn a_worker_is_tried_three_times_before_the_leave_ends_without_it() {
        let (mut m, out) = start(&["a"], &[2], 1);
        assert_eq!(out, [ask(2)]);
        for _ in 1..TRIES {
            // What it was told before the link closed counts for nothing.
            let tell = Output::Tell(2, "a".into());
            assert_eq!(step(&mut m, answer(2, "a", false)), [tell]);
            assert_eq!(step(&mut m, Input::Lost(2)), []);
            for _ in 1..REST_TICKS {
                assert_eq!(step(&mut m, Input::Tick), []);
            }
            assert_eq!(step(&mut m, Input::Tick), [ask(2)]);
        }
        assert_eq!(step(&mut m, Input::Lost(2)), [Output::Over(None)]);
    }

    #[test]
    fn alone_the_leave_ends_at_once_and_a_newcomer_is_asked_while_it_runs() {
        assert_eq!(start(&["a"], &[], 3).1, [Output::Over(None)]);
        let (mut m, _) = start(&["a"], &[2], 1);
        assert_eq!(step(&mut m, Input::Joined(3)), []);
        assert_eq!(step(&mut m, Input::Lost(2)), [ask(3)]);
    }

    /// A worker that leaves before its join is done asks the members once
    /// it is, and gives up after some requests that nobody answers.
    #[test]
    fn a_worker_that_still_joins_waits_for_the_members() {
        let start = || Input::Start {
            maps: ["a".to_string()].into(),
            workers: Vec::new(),
            width: 1,
        };
        let mut m = Leave::default();
        step(&mut m, Input::Joining(2));
        assert_eq!(step(&mut m, Input::AsksToJoin), []);
        assert_eq!(step(&mut m, start()), []);
        let mut unanswered = m.clone();
        assert_eq!(step(&mut m, Input::Joined(3)), [ask(3)]);
        assert_eq!(step(&mut m, Input::InGroup), []);
        assert_eq!(step(&mut m, Input::Gone(3)), [Output::Over(None)]);
        for _ in 0..2 * TRIES {
            assert_eq!(step(&mut unanswered, Input::AsksToJoin), []);
        }
        let out = step(&mut unanswered, Input::AsksToJoin);
        assert_eq!(out, [Output::Over(None)]);
    }

    #[test]
    fn the_leave_machine_obeys_the_laws_of_state_machines() {
        let mut x = 7u64;
        let mut inputs = vec![Input::Start {
            maps: ["a", "b"].map(String::from).into(),
            workers: vec![2, 3, 4],
            width: 2,
        }];
        inputs.extend((0..300).map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            let from = 2 + (x >> 61) % 4;
            let map = if x >> 40 & 1 == 0 { "a" } else { "b" };
            match (x >> 44) % 18 {
                16 => Input::AsksToJoin,
                17 => Input::Joining(1),
                0 => answer(from, map, true),
                1 | 2 => answer(from, map, false),
                3 | 4 => Input::Lost(from),
                5 => Input::Gone(from),
                6 => Input::Leaves(from),
                7 => Input::Joined(from),
                _ => Input::Tick,
            }
        }));
        law::determinism(Leave::default, &inputs).unwrap();
        law::whole_state(Leave::default(), &inputs[..60]).unwrap();
    }
}
