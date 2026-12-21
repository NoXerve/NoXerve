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
//!   differ and asks again after them on the same link. Links keep order, so
//!   the answer to that question says that the other has merged them.
//! - Every question has a **number**, which its answer returns. Only the
//!   answer to the newest question about a map counts: an answer to an
//!   earlier one, given before the entries came, shows nothing.
//! - What one worker is asked between a first question and the end of the
//!   link is one **attempt**. Its questions all go over one link, and so to
//!   one start of that worker: what two starts of it hold is never added up.
//! - A worker that leaves too says so and counts for nothing: two workers
//!   that leave at once never take each other for the one that stays.
//! - A worker whose link closes, or to which no link opens, is asked again
//!   after [`REST_TICKS`], [`TRIES`] times in all; meanwhile the next one is
//!   asked.
//!
//! The workers to ask are those the start names, in its order, then the
//! others the machine heard join the view and not leave it: a member that
//! joined between the moment the worker read its view and the start is
//! asked too.
//!
//! The leave is **over** once one worker holds every map, or once no worker
//! is left to ask: none is in the view, each said that it leaves, or every
//! try to reach each of them failed. A worker whose join is still under way
//! has no one in its view yet: it waits for the join, for [`TRIES`] requests
//! to each address. No duration decides it.
//!
//! A start that a later start of the same worker **passed** asks nobody: the
//! others refuse its links. Its leave is over at once, with no worker that
//! holds the maps, also when it learns of the later start in the middle.
//! Another worker that leaves and asked it loses that link, and asks the
//! worker again over a link to the later start.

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
    /// This worker answered a question; `equal`: its digest shows that it
    /// holds every entry of the map.
    Answer {
        /// Who.
        from: WorkerId,
        /// The question.
        question: u64,
        /// Whether its copy lacks nothing.
        equal: bool,
    },
    /// This worker answered a question: it leaves too.
    Leaves {
        /// Who.
        from: WorkerId,
        /// The question.
        question: u64,
    },
    /// The link of this attempt closed, or none opened.
    Lost(u64),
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
    /// A later start of this worker passed this one. Nobody takes anything
    /// from it any more.
    Passed,
}

/// One output of the `leave` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Open a link to this worker, and ask it on that link whether it holds
    /// these maps.
    Ask {
        /// Who.
        to: WorkerId,
        /// The attempt.
        attempt: u64,
        /// The questions, by number: the map each is about.
        questions: BTreeMap<u64, String>,
    },
    /// Send the entries that the answer to a question showed to be missing,
    /// and after them, on the same link, the next question about the map.
    Tell {
        /// The question answered.
        answered: u64,
        /// The next question.
        next: u64,
    },
    /// Nothing more to ask: this worker holds every map, or no worker does.
    /// Comes once.
    Over(Option<WorkerId>),
}

/// One attempt with a worker: what it has not shown to hold yet.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Attempt {
    number: u64,
    /// The newest question about each map it has not shown to hold, by
    /// number: the map, and whether the entries went before the question.
    open: BTreeMap<u64, (String, bool)>,
}

/// The `leave` state machine. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Leave {
    /// Started, and not over.
    running: bool,
    /// The workers heard to join the view and not heard to leave it,
    /// whether the leave runs or not.
    members: BTreeSet<WorkerId>,
    maps: BTreeSet<String>,
    width: usize,
    /// Ticks since the start.
    now: u64,
    /// Not asked yet, in order.
    next: VecDeque<WorkerId>,
    asked: BTreeMap<WorkerId, Attempt>,
    /// The last number given to a question or an attempt.
    last: u64,
    /// Tried without success, with the tick to try them again at.
    resting: BTreeMap<WorkerId, u64>,
    /// How often each worker was tried.
    tries: BTreeMap<WorkerId, u32>,
    /// While the worker joins a group: how many requests a leave still
    /// waits for.
    joining: Option<usize>,
    /// Passed by a later start.
    passed: bool,
}

impl Leave {
    fn over(&mut self, holder: Option<WorkerId>, out: &mut Vec<Output>) {
        self.running = false;
        self.next.clear();
        self.asked.clear();
        self.resting.clear();
        out.push(Output::Over(holder));
    }

    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Asks the next workers, up to `width` at once. With nobody asked and
    /// nobody left to ask, the leave is over.
    fn ask(&mut self, out: &mut Vec<Output>) {
        while self.asked.len() < self.width {
            let Some(to) = self.next.pop_front() else {
                break;
            };
            *self.tries.entry(to).or_default() += 1;
            let attempt = self.number();
            let maps: Vec<String> = self.maps.iter().cloned().collect();
            let questions: BTreeMap<u64, String> =
                maps.into_iter().map(|m| (self.number(), m)).collect();
            let open = questions.iter().map(|(&n, m)| (n, (m.clone(), false)));
            let open = open.collect();
            self.asked.insert(
                to,
                Attempt {
                    number: attempt,
                    open,
                },
            );
            out.push(Output::Ask {
                to,
                attempt,
                questions,
            });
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
            let mut next: VecDeque<WorkerId> = workers.into();
            for &m in &self.members {
                if !next.contains(&m) {
                    next.push_back(m);
                }
            }
            *self = Self {
                running: true,
                maps,
                width: width.max(1),
                next,
                members: std::mem::take(&mut self.members),
                joining: self.joining,
                passed: self.passed,
                last: self.last,
                ..Self::default()
            };
            match self.passed {
                true => self.over(None, out),
                false => self.ask(out),
            }
            return;
        }
        match input {
            Input::Joining(addrs) => self.joining = Some(addrs * TRIES as usize),
            Input::InGroup => self.joining = None,
            Input::Passed => self.passed = true,
            Input::Joined(id) => {
                self.members.insert(id);
            }
            Input::Gone(id) => {
                self.members.remove(&id);
            }
            _ => {}
        }
        if !self.running {
            return;
        }
        match input {
            Input::Start { .. } | Input::Joining(_) => {}
            Input::InGroup => self.ask(out),
            Input::Passed => self.over(None, out),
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
            Input::Answer {
                from,
                question,
                equal,
            } => {
                let next = self.last + 1;
                let Some(asked) = self.asked.get_mut(&from) else {
                    return;
                };
                // Not open: an answer to an earlier question.
                let Some((map, told)) = asked.open.remove(&question) else {
                    return;
                };
                if !equal && !told {
                    asked.open.insert(next, (map, true));
                    self.last = next;
                    out.push(Output::Tell {
                        answered: question,
                        next,
                    });
                } else if asked.open.is_empty() {
                    self.over(Some(from), out);
                }
            }
            Input::Leaves { from, question } => {
                let asked = self.asked.get(&from);
                if asked.is_some_and(|a| a.open.contains_key(&question)) {
                    self.forget(from);
                    self.ask(out);
                }
            }
            Input::Gone(id) => {
                self.forget(id);
                self.ask(out);
            }
            Input::Lost(attempt) => {
                let lost = self.asked.iter().find(|(_, a)| a.number == attempt);
                let Some((&id, _)) = lost else {
                    return;
                };
                self.asked.remove(&id);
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
mod tests;
