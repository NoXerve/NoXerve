//! Request pedigrees (protocol.md, sections 6.10 and 9.3): the request id a
//! call keeps across its retries and second copies, the root its call tree
//! began at, and the marks by which callers say which roots are closed.
//!
//! A call this worker makes for nobody, or a call a client sends it, opens
//! a **root**: one number of this worker's start. The root's request id
//! derives from the root; a call made while another runs derives its id
//! from its parent's, its function and its arguments, so the same call
//! made again, by a retry of the parent on another worker or by a retry of
//! its own, has the same id. Every attempt of a call carries its id, and
//! the draws of its routing are taken at it.
//!
//! A root closes when its call ends. A client's root stays open while its
//! connection is open, for at most [`HELD`] of its later roots, since the
//! client may send the call again on the same connection. The **mark** is
//! the number of the oldest root still open, or of the next root when none
//! is; it only grows. Every call carries the mark of its root's start, as
//! the sender knows it, and every worker keeps the greatest mark it has
//! seen for each start: what [`effect`](noxerve_replication::effect)
//! records are collected by.

#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::effect::{Claim, Knowledge, RequestId, Root, child_request};

use crate::wire;

/// The most finished roots a client's connection keeps open.
pub(crate) const HELD: usize = 256;

/// What travels with a call: its request id, its root and its root's mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pedigree {
    /// The call's id, the same for every attempt of it.
    pub request: RequestId,
    /// Where its call tree began.
    pub root: Root,
    /// The mark of the root's start, as the sender knows it.
    pub mark: u64,
}

impl Pedigree {
    /// The pedigree of a call of `function` with `args` that this call
    /// makes while it runs.
    pub(crate) fn child(&self, function: &str, args: &[Value]) -> Pedigree {
        Pedigree {
            request: child_request(&self.request, function, &wire::to_cbor(&args)),
            ..*self
        }
    }
}

tokio::task_local! {
    /// The pedigree of the call that the current task runs, for the calls
    /// a function of the program makes.
    pub(crate) static CURRENT: Pedigree;
}

/// The pedigree of the call the current task runs, if it runs one.
pub(crate) fn current() -> Option<Pedigree> {
    CURRENT.try_with(|p| *p).ok()
}

/// This start's roots, and what it knows of other starts.
pub(crate) struct Roots {
    me: WorkerId,
    incarnation: Incarnation,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next: u64,
    open: BTreeSet<u64>,
    /// The greatest mark seen for each other start.
    marks: BTreeMap<(WorkerId, Incarnation), u64>,
    /// The incarnation each member's latest hello named.
    lifetimes: BTreeMap<WorkerId, Incarnation>,
    /// The runs of claims this start began, while they run.
    running: BTreeSet<u64>,
    next_run: u64,
}

impl State {
    fn mark(&self) -> u64 {
        self.open.first().copied().unwrap_or(self.next)
    }
}

impl Roots {
    pub(crate) fn new(me: WorkerId, incarnation: Incarnation) -> Arc<Roots> {
        Arc::new(Roots {
            me,
            incarnation,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("roots lock")
    }

    /// Opens a root, and gives the pedigree of its call; the root closes
    /// when the guard goes.
    pub(crate) fn open(self: &Arc<Self>, request: Option<RequestId>) -> (Pedigree, RootGuard) {
        let mut st = self.lock();
        let number = st.next;
        st.next += 1;
        st.open.insert(number);
        let root = Root {
            worker: self.me,
            incarnation: self.incarnation,
            number,
        };
        let pedigree = Pedigree {
            request: request.unwrap_or_else(|| root.request()),
            root,
            mark: st.mark(),
        };
        let guard = RootGuard {
            roots: self.clone(),
            number,
            held: None,
        };
        (pedigree, guard)
    }

    fn close(&self, numbers: impl IntoIterator<Item = u64>) {
        let mut st = self.lock();
        for n in numbers {
            st.open.remove(&n);
        }
    }

    /// This start's mark.
    #[cfg(test)]
    pub(crate) fn mark(&self) -> u64 {
        self.lock().mark()
    }

    /// `pedigree` with the latest mark this worker knows for its root.
    pub(crate) fn refresh(&self, mut pedigree: Pedigree) -> Pedigree {
        let st = self.lock();
        let start = pedigree.root.start();
        pedigree.mark = if start == (self.me, self.incarnation) {
            st.mark()
        } else {
            st.marks
                .get(&start)
                .copied()
                .unwrap_or(0)
                .max(pedigree.mark)
        };
        pedigree
    }

    /// Takes in the mark a call carried for its root's start.
    pub(crate) fn learn(&self, pedigree: &Pedigree) {
        let start = pedigree.root.start();
        if start == (self.me, self.incarnation) {
            return;
        }
        let mut st = self.lock();
        let m = st.marks.entry(start).or_default();
        *m = (*m).max(pedigree.mark);
    }

    /// Takes in that `member` runs incarnation `incarnation` now, as its
    /// link's hello says: every other start of it is over.
    pub(crate) fn lifetime(&self, member: WorkerId, incarnation: Incarnation) {
        if member != self.me {
            self.lock().lifetimes.insert(member, incarnation);
        }
    }

    /// A claim of a new run on this start; the run counts as running until
    /// [`Roots::ran`].
    pub(crate) fn claim(&self) -> Claim {
        let mut st = self.lock();
        let run = st.next_run;
        st.next_run += 1;
        st.running.insert(run);
        Claim {
            worker: self.me,
            incarnation: self.incarnation,
            run,
        }
    }

    /// Whether `claim` is a claim of this start.
    pub(crate) fn mine(&self, claim: Claim) -> bool {
        claim.worker == self.me && claim.incarnation == self.incarnation
    }

    /// Whether `claim` is a run of this start that still runs.
    pub(crate) fn runs(&self, claim: Claim) -> bool {
        claim.worker == self.me
            && claim.incarnation == self.incarnation
            && self.lock().running.contains(&claim.run)
    }

    /// The run of `claim` ended.
    pub(crate) fn ran(&self, claim: Claim) {
        self.lock().running.remove(&claim.run);
    }

    /// What this worker knows now, for effect records.
    pub(crate) fn known(&self) -> Known {
        let st = self.lock();
        let mut marks = st.marks.clone();
        marks.insert((self.me, self.incarnation), st.mark());
        Known {
            me: (self.me, self.incarnation),
            marks,
            lifetimes: st.lifetimes.clone(),
            running: st.running.clone(),
            next_run: st.next_run,
        }
    }
}

/// A snapshot of what a worker knows of starts, marks and its own runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    me: (WorkerId, Incarnation),
    marks: BTreeMap<(WorkerId, Incarnation), u64>,
    lifetimes: BTreeMap<WorkerId, Incarnation>,
    running: BTreeSet<u64>,
    next_run: u64,
}

#[cfg(test)]
impl Known {
    /// What start `(me, incarnation)` knows before it ran anything.
    pub(crate) fn test(me: WorkerId, incarnation: Incarnation) -> Self {
        Self {
            me: (me, incarnation),
            marks: BTreeMap::new(),
            lifetimes: BTreeMap::new(),
            running: BTreeSet::new(),
            next_run: 0,
        }
    }

    /// What start `(me, incarnation)` knows when the latest start of
    /// each worker is `lifetimes`, its runs below `next_run` were begun
    /// and `running` still run.
    pub(crate) fn sim(
        me: (WorkerId, Incarnation),
        lifetimes: BTreeMap<WorkerId, Incarnation>,
        running: BTreeSet<u64>,
        next_run: u64,
    ) -> Self {
        Self {
            me,
            marks: BTreeMap::new(),
            lifetimes,
            running,
            next_run,
        }
    }
}

impl Knowledge for Known {
    fn mark(&self, start: (WorkerId, Incarnation)) -> Option<u64> {
        self.marks.get(&start).copied()
    }

    fn over(&self, (worker, incarnation): (WorkerId, Incarnation)) -> bool {
        if worker == self.me.0 {
            return incarnation != self.me.1;
        }
        self.lifetimes
            .get(&worker)
            .is_some_and(|&i| i != incarnation)
    }

    fn stopped(&self, c: Claim) -> bool {
        if c.start() == self.me {
            // A run of this start that is not running any more ended
            // without recording its outcome.
            return c.run < self.next_run && !self.running.contains(&c.run);
        }
        self.over(c.start())
    }
}

/// Keeps a root open; closes it when dropped, or, for a client's call,
/// hands it to the connection that keeps it open a while longer.
pub(crate) struct RootGuard {
    roots: Arc<Roots>,
    number: u64,
    held: Option<Arc<KeptRoots>>,
}

impl RootGuard {
    /// Keeps the root open after its call ends, in `held`.
    pub(crate) fn hold_in(mut self, held: Arc<KeptRoots>) -> Self {
        self.held = Some(held);
        self
    }
}

impl Drop for RootGuard {
    fn drop(&mut self) {
        match &self.held {
            Some(held) => {
                let closing = held.push(self.number);
                self.roots.close(closing);
            }
            None => self.roots.close([self.number]),
        }
    }
}

/// The finished roots a client's connection keeps open, oldest first.
pub(crate) struct KeptRoots {
    roots: Arc<Roots>,
    numbers: Mutex<Option<VecDeque<u64>>>,
}

impl KeptRoots {
    pub(crate) fn new(roots: Arc<Roots>) -> Arc<KeptRoots> {
        Arc::new(KeptRoots {
            roots,
            numbers: Mutex::new(Some(VecDeque::new())),
        })
    }

    /// Keeps `number`; gives the numbers to close now: the oldest past
    /// [`HELD`], or `number` itself once the connection closed.
    fn push(&self, number: u64) -> Vec<u64> {
        let mut guard = self.numbers.lock().expect("held lock");
        let Some(numbers) = guard.as_mut() else {
            return vec![number];
        };
        numbers.push_back(number);
        let mut out = Vec::new();
        while numbers.len() > HELD {
            out.extend(numbers.pop_front());
        }
        out
    }

    /// The connection closed: every root it kept closes.
    pub(crate) fn close(&self) {
        let numbers = self.numbers.lock().expect("held lock").take();
        self.roots.close(numbers.into_iter().flatten());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_the_oldest_open_root() {
        let roots = Roots::new(1, 9);
        let (a, ga) = roots.open(None);
        let (b, gb) = roots.open(None);
        assert_eq!((a.root.number, b.root.number), (0, 1));
        assert_eq!(roots.mark(), 0);
        drop(gb);
        assert_eq!(roots.mark(), 0);
        drop(ga);
        assert_eq!(roots.mark(), 2);
        assert_eq!(a.request, a.root.request());
    }

    #[test]
    fn a_connection_keeps_its_finished_roots_open() {
        let roots = Roots::new(1, 9);
        let held = KeptRoots::new(roots.clone());
        let guards: Vec<_> = (0..HELD + 2)
            .map(|_| roots.open(None).1.hold_in(held.clone()))
            .collect();
        drop(guards);
        // The two oldest closed; the rest wait for the connection.
        assert_eq!(roots.mark(), 2);
        held.close();
        assert_eq!(roots.mark(), HELD as u64 + 2);
    }

    #[test]
    fn a_child_keeps_its_root_and_names_its_call() {
        let roots = Roots::new(1, 9);
        let (p, _g) = roots.open(None);
        let c = p.child("kv.put", &[Value::Int(1)]);
        assert_eq!(c.root, p.root);
        assert_eq!(c, p.child("kv.put", &[Value::Int(1)]));
        assert_ne!(c.request, p.child("kv.put", &[Value::Int(2)]).request);
    }
}
