//! The lists of workers whose digests an answer gives: whom the worker
//! that answered knows. An answer counts once this worker has each of
//! them, its own or one it fetched.
//!
//! The universe, the view and the workers asked are digest trees
//! ([`Tree`]), kept as workers come and go, so no step hashes a whole list.
//! A worker whose own list differs from a digest that an answer gave learns
//! the workers it lacks by a fetch ([`Fetch`]) from one worker that gave
//! that digest, range by range: each question names the ranges still due,
//! and each reply names the workers of a range if they are few, else the
//! digests of the range's halves. No frame names a whole list. The losses
//! of state are few, and come whole.
//!
//! A worker asks for no list while its own first view is not complete:
//! the workers it asks are still growing then, and most answers' lists are
//! its own once it is. Its first view completing is the event it waits
//! for.

use noxerve_replication::tree::{Changed, Fetch, Part, Prefix, Tree};

use super::*;

/// The context of the digest trees of lists of workers.
pub(crate) const WORKERS: &str = "noxerve 2026 worker tree";

/// The most workers a reply names of one range: it names the digests of
/// the halves of a range that holds more.
pub(crate) const FEW: usize = 16;

/// The digest tree of `workers`.
pub(crate) fn tree_of(workers: impl IntoIterator<Item = WorkerId>) -> Tree<WorkerId> {
    Tree::of(WORKERS, workers)
}

/// A list this worker fetches, and from whom.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Wanted {
    /// The worker asked: one whose answer gave the list's digest.
    pub(super) from: WorkerId,
    /// The digest of the list fetched: the one the answers gave, or, for a
    /// universe that grew since, the one the worker has now.
    target: Digest,
    /// The ranges still due of a universe or a view; `None` for the
    /// losses, which come whole.
    fetch: Option<Fetch>,
    /// For the losses: whether the question is under way.
    asked: bool,
}

/// What a question asks of one list of a worker.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Asked {
    /// The digest of the list.
    pub(crate) of: Digest,
    /// The ranges asked about.
    pub(crate) ranges: Vec<Prefix>,
}

/// What a reply names of one list.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Ranges {
    /// The digest the question named.
    pub(crate) of: Digest,
    /// The digest of the list now.
    pub(crate) now: Digest,
    /// Each range asked about, and what the list holds there.
    pub(crate) parts: Vec<(Prefix, Part<WorkerId>)>,
}

/// What this worker asks one worker of its lists.
#[derive(Default)]
struct Asks {
    universe: Option<Asked>,
    view: Option<Asked>,
    losses: bool,
}

impl Pins {
    /// Adds `worker` to the universe; whether it was not there.
    pub(super) fn see(&mut self, worker: WorkerId) -> bool {
        let new = self.universe.insert(worker);
        if new {
            self.universe_tree.insert(worker);
            self.grew.0.push(worker);
        }
        new
    }

    /// Notes that this worker asked `worker`; whether it had not.
    pub(super) fn mark_asked(&mut self, worker: WorkerId) -> bool {
        let new = self.asked.insert(worker);
        if new {
            self.asked_tree.insert(worker);
        }
        new
    }

    /// Makes `members` the view.
    pub(super) fn set_view(&mut self, members: BTreeSet<WorkerId>) {
        for gone in self.view.difference(&members) {
            self.view_tree.remove(gone);
        }
        for new in members.difference(&self.view) {
            self.view_tree.insert(*new);
        }
        self.view = members;
    }

    /// The view and `asker`.
    pub(crate) fn view_with(&self, asker: WorkerId) -> Tree<WorkerId> {
        self.view_tree.with(asker)
    }

    /// What this worker names of its list `list` to `asker`, which asked
    /// `asked`: the view with the asker, or the universe.
    pub(crate) fn ranges(&self, list: List, asker: WorkerId, asked: &Asked) -> Ranges {
        let tree = match list {
            List::View => self.view_with(asker),
            List::Universe | List::Losses => self.universe_tree.clone(),
        };
        let parts = (asked.ranges.iter())
            .map(|r| (*r, tree.part(r, FEW)))
            .collect();
        Ranges {
            of: asked.of,
            now: tree.digest(),
            parts,
        }
    }

    /// This worker's own list that an answer's list of `list` counts as
    /// known by, if their digests are equal: its universe, or the workers
    /// it asked and itself.
    fn own(&self, list: List) -> Option<&Tree<WorkerId>> {
        match list {
            List::Universe => Some(&self.universe_tree),
            List::View => Some(&self.asked_tree),
            List::Losses => None,
        }
    }

    /// Whether this worker has the list `need`: its own has that digest,
    /// or it took one in that does.
    fn knows(&self, need: &(List, Digest)) -> bool {
        self.taken.contains(need)
            || match self.own(need.0) {
                Some(own) => own.digest() == need.1,
                None => need.1 == digest([]),
            }
    }

    /// Counts the whole answers of `workers` whose lists this worker has,
    /// and asks for the lists that are missing, each of one worker.
    pub(super) fn recount(
        &mut self,
        workers: impl IntoIterator<Item = WorkerId>,
        out: &mut Vec<Output>,
    ) {
        // Only a worker that catches up asks those in others' views.
        let catching_up = self.catch_up.is_some();
        let mut ready = Vec::new();
        for worker in workers {
            let Some(answer) = self.answers.get(&worker).filter(|a| a.whole) else {
                continue;
            };
            let missing: Vec<(List, Digest)> = (answer.needs.iter().copied())
                .filter(|n| !self.knows(n) && (catching_up || n.0 != List::View))
                .collect();
            if missing.is_empty() {
                ready.push(worker);
            }
            for need in missing {
                self.waiting.entry(need).or_default().insert(worker);
                self.want(need, worker);
            }
        }
        self.ask_lists(out);
        for worker in ready {
            self.heard_of(worker, out);
        }
        self.learned(out);
    }

    /// Fetches the list `need` from `worker`, unless it fetches it already,
    /// or its first view is not complete yet.
    fn want(&mut self, need: (List, Digest), worker: WorkerId) {
        if !self.complete || self.wanted.contains_key(&need) {
            return;
        }
        let fetch = match self.own(need.0) {
            Some(own) => match Fetch::new(need.1, own) {
                Some(fetch) => Some(fetch),
                None => return,
            },
            None => None,
        };
        let wanted = Wanted {
            from: worker,
            target: need.1,
            fetch,
            asked: false,
        };
        self.wanted.insert(need, wanted);
    }

    /// The first view is complete: fetches every list an answer waits for.
    pub(super) fn want_waiting(&mut self, out: &mut Vec<Output>) {
        let needs: Vec<(List, Digest)> = self.waiting.keys().copied().collect();
        for need in needs {
            if let Some(worker) = self.giver(need, None) {
                self.want(need, worker);
            }
        }
        self.ask_lists(out);
    }

    /// A worker other than `but` whose whole answer gave the list `need`.
    fn giver(&self, need: (List, Digest), but: Option<WorkerId>) -> Option<WorkerId> {
        let waiting = self.waiting.get(&need)?;
        let gave = |w: &WorkerId| {
            Some(*w) != but
                && (self.answers.get(w)).is_some_and(|a| a.whole && a.needs.contains(&need))
        };
        waiting.iter().copied().find(gave)
    }

    /// Asks each worker for the ranges of its lists that are due and not
    /// asked yet. A worker is asked of one digest of a list at a time.
    pub(super) fn ask_lists(&mut self, out: &mut Vec<Output>) {
        let mut asks: BTreeMap<WorkerId, Asks> = BTreeMap::new();
        for ((list, _), wanted) in self.wanted.iter_mut() {
            let ask = asks.entry(wanted.from).or_default();
            let slot = match list {
                List::Universe => &mut ask.universe,
                List::View => &mut ask.view,
                List::Losses => {
                    ask.losses |= !std::mem::replace(&mut wanted.asked, true);
                    continue;
                }
            };
            if slot.is_some() {
                continue;
            }
            if let Some(fetch) = wanted.fetch.as_mut() {
                let ranges = fetch.asks();
                if !ranges.is_empty() {
                    let of = wanted.target;
                    *slot = Some(Asked { of, ranges });
                }
            }
        }
        let id = self.listing;
        for (to, ask) in asks {
            if ask.universe.is_some() || ask.view.is_some() || ask.losses {
                out.push(Output::AskWorkers {
                    id,
                    to,
                    universe: ask.universe,
                    view: ask.view,
                    losses: ask.losses,
                });
            }
        }
    }

    /// Takes worker `from`'s reply naming its lists: ranges of its universe
    /// and its view, and the digest of its losses, which the driver
    /// recorded.
    pub(super) fn take_lists(
        &mut self,
        from: WorkerId,
        universe: Option<Ranges>,
        view: Option<Ranges>,
        losses: Option<Digest>,
        out: &mut Vec<Output>,
    ) {
        let mut known = Vec::new();
        if let Some(r) = universe {
            self.take_ranges(List::Universe, from, r, &mut known, out);
        }
        if let Some(r) = view {
            self.take_ranges(List::View, from, r, &mut known, out);
        }
        if let Some(now) = losses {
            // Its losses as they are by then, which only grow: they count
            // for the digest its answer gave, and for this one.
            let asked: Vec<(List, Digest)> = (self.wanted.iter())
                .filter(|((l, _), w)| *l == List::Losses && w.from == from)
                .map(|(n, _)| *n)
                .collect();
            for need in asked.into_iter().chain([(List::Losses, now)]) {
                self.wanted.remove(&need);
                self.taken.insert(need);
                known.push(need);
            }
        }
        let mut workers = BTreeSet::new();
        for need in known {
            workers.extend(self.waiting.remove(&need).unwrap_or_default());
        }
        workers.extend(self.own_grown());
        self.recount(workers, out);
    }

    /// Takes the ranges `r` that `from` named of its list `list`.
    fn take_ranges(
        &mut self,
        list: List,
        from: WorkerId,
        r: Ranges,
        known: &mut Vec<(List, Digest)>,
        out: &mut Vec<Output>,
    ) {
        let fetched = (self.wanted.iter())
            .find(|((l, _), w)| *l == list && w.from == from && w.target == r.of)
            .map(|(n, _)| *n);
        let Some(need) = fetched else {
            return;
        };
        let mut wanted = self.wanted.remove(&need).expect("a list fetched");
        let Some(mut fetch) = wanted.fetch.take() else {
            self.wanted.insert(need, wanted);
            return;
        };
        let mut changed = r.now != r.of;
        if !changed {
            for (range, part) in r.parts {
                let own = self.own(list).expect("a list of workers");
                match fetch.take(own, range, part) {
                    Ok(workers) if workers.is_empty() => {}
                    Ok(workers) => match list {
                        List::View => self.ask_also(&workers, out),
                        List::Universe | List::Losses => self.step(Input::Seen(workers), out),
                    },
                    Err(Changed) => {
                        changed = true;
                        break;
                    }
                }
            }
        }
        if !changed && fetch.is_done() {
            self.taken.insert(need);
            known.push(need);
            return;
        }
        if !changed {
            wanted.fetch = Some(fetch);
            self.wanted.insert(need, wanted);
            return;
        }
        match list {
            // Its universe grew since, and only grows: the workers it has
            // now count for its answer.
            List::Universe | List::Losses => match Fetch::new(r.now, &self.universe_tree) {
                Some(again) => {
                    wanted.target = r.now;
                    wanted.fetch = Some(again);
                    self.wanted.insert(need, wanted);
                }
                None => {
                    self.taken.insert(need);
                    known.push(need);
                }
            },
            // Its view is another by now: its pins were picked by a view
            // that this worker cannot learn of it any more, so it asks for
            // them again, and fetches the list from another worker that
            // gave its digest.
            List::View => {
                if (self.answers.get(&from)).is_some_and(|a| a.needs.contains(&need)) {
                    self.answers.remove(&from);
                    self.ask_each([from].iter(), out);
                }
                fetch.again();
                wanted.fetch = Some(fetch);
                self.pass_on(need, wanted, from);
            }
        }
    }

    /// Fetches `need` from another worker that gave it than `but`, which
    /// went or changed, going on where `wanted` got to: the list is the one
    /// its digest names, whoever names it. With nobody, it is fetched once
    /// an answer that gives it comes again.
    fn pass_on(&mut self, need: (List, Digest), mut wanted: Wanted, but: WorkerId) {
        if let Some(other) = self.giver(need, Some(but)) {
            wanted.from = other;
            wanted.asked = false;
            self.wanted.insert(need, wanted);
        }
    }

    /// Worker `worker` will answer no question of lists: its last link
    /// closed, or it lost its state. Each list fetched from it is fetched
    /// from another that gave it.
    pub(super) fn lists_gone(&mut self, worker: WorkerId) {
        let of: Vec<(List, Digest)> = (self.wanted.iter())
            .filter(|(_, w)| w.from == worker)
            .map(|(n, _)| *n)
            .collect();
        for need in of {
            let mut wanted = self.wanted.remove(&need).expect("a list fetched");
            if let Some(f) = wanted.fetch.as_mut() {
                f.again();
            }
            self.pass_on(need, wanted, worker);
        }
    }

    /// The questions of lists to `workers` may be lost: each is asked
    /// again. Returns whether there was one.
    pub(super) fn lists_again(&mut self, workers: &BTreeSet<WorkerId>) -> bool {
        let mut any = false;
        for wanted in self.wanted.values_mut() {
            if workers.contains(&wanted.from) {
                any = true;
                wanted.asked = false;
                if let Some(f) = wanted.fetch.as_mut() {
                    f.again();
                }
            }
        }
        any
    }

    /// Whether this worker fetches a list from `worker`.
    pub(super) fn fetches_from(&self, worker: WorkerId) -> bool {
        self.wanted.values().any(|w| w.from == worker)
    }

    /// The workers whose answers wait for a list that this worker's own
    /// universe, or the workers it asked, have become; those lists are
    /// fetched no more.
    pub(super) fn own_grown(&mut self) -> BTreeSet<WorkerId> {
        let mut workers = BTreeSet::new();
        for list in [List::Universe, List::View] {
            let need = (list, self.own(list).expect("a list of workers").digest());
            workers.extend(self.waiting.remove(&need).unwrap_or_default());
            self.wanted.remove(&need);
        }
        workers
    }

    /// What this worker asks of `worker` while it fetches lists from it,
    /// every range still due: for a search, which takes questions for
    /// asked as they come.
    #[cfg(test)]
    pub(crate) fn lists_asked(&self, worker: WorkerId) -> (Option<Asked>, Option<Asked>, bool) {
        let mut asks = Asks::default();
        for ((list, _), w) in self.wanted.iter().filter(|(_, w)| w.from == worker) {
            let asked = w.fetch.as_ref().map(|f| Asked {
                of: w.target,
                ranges: f.due(),
            });
            match list {
                List::Universe => asks.universe = asks.universe.or(asked),
                List::View => asks.view = asks.view.or(asked),
                List::Losses => asks.losses = true,
            }
        }
        (asks.universe, asks.view, asks.losses)
    }
}
