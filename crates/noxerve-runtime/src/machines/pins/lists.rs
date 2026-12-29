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
//! digests of the range's halves. The losses of state are a digest tree
//! of pairs of a worker and the start after its loss, fetched the same way.
//! No frame names a whole list.
//!
//! A worker asks for no list while its own first view is not complete:
//! the workers it asks are still growing then, and most answers' lists are
//! its own once it is. Its first view completing is the event it waits
//! for.

use noxerve_replication::tree::{Changed, Fetch, Key, Part, Prefix, Tree};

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

/// A loss of state: the worker, and the start after it.
pub(crate) type Loss = (WorkerId, Incarnation);

/// The digest tree of `losses`, each worker's last.
pub(crate) fn loss_tree_of(losses: impl IntoIterator<Item = Loss>) -> Tree<Loss> {
    Tree::of(WORKERS, losses)
}

/// What a list `tree` holds in the ranges `asked` asks about.
pub(crate) fn ranges_of<K: Key>(tree: &Tree<K>, asked: &Asked) -> Ranges<K> {
    let parts = (asked.ranges.iter())
        .map(|r| (*r, tree.part(r, FEW)))
        .collect();
    Ranges {
        of: asked.of,
        now: tree.digest(),
        parts,
    }
}

/// A list this worker fetches, and from whom.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Wanted {
    /// The worker asked: one whose answer gave the list's digest.
    pub(super) from: WorkerId,
    /// The digest of the list fetched: the one the answers gave, or, for a
    /// universe that grew since, the one the worker has now.
    target: Digest,
    /// The ranges still due.
    fetch: Fetch,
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
pub(crate) struct Ranges<K = WorkerId> {
    /// The digest the question named.
    pub(crate) of: Digest,
    /// The digest of the list now.
    pub(crate) now: Digest,
    /// Each range asked about, and what the list holds there.
    pub(crate) parts: Vec<(Prefix, Part<K>)>,
}

/// What this worker asks one worker of its lists.
#[derive(Default)]
struct Asks {
    universe: Option<Asked>,
    view: Option<Asked>,
    losses: Option<Asked>,
}

impl Pins {
    /// Adds `worker` to the universe; whether it was not there.
    pub(super) fn see(&mut self, worker: WorkerId) -> bool {
        let new = self.universe.insert(worker);
        if new {
            self.universe_tree.insert(worker);
            self.grew.0.push(worker);
            self.gate_new(worker);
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
    /// `asked`: the universe, or the view with the asker. Of the view, the
    /// one the last answer to the asker named, if the asker asks about
    /// that one and it was kept; else the view now, and a view that
    /// changed since the answer differs from the one asked about.
    pub(crate) fn ranges(&self, list: List, asker: WorkerId, asked: &Asked) -> Ranges {
        match list {
            List::View => {
                let mut kept = self.answered_by.get(&asker).into_iter().flatten();
                match kept.find(|by| by.digest() == asked.of) {
                    Some(by) => ranges_of(by, asked),
                    None => ranges_of(&self.view_with(asker), asked),
                }
            }
            List::Universe | List::Losses => ranges_of(&self.universe_tree, asked),
        }
    }

    /// How many workers it asked as it caught up (tests only).
    #[cfg(test)]
    pub(crate) fn asked_count(&self) -> usize {
        self.asked.len()
    }

    /// The views kept for askers' fetches ([`Input::Answered`]), for tests.
    #[cfg(test)]
    pub(crate) fn answered_by(&self) -> impl Iterator<Item = &Tree<WorkerId>> {
        self.answered_by.values().flatten()
    }

    /// The view, as a digest tree, for tests.
    #[cfg(test)]
    pub(crate) fn view_tree(&self) -> &Tree<WorkerId> {
        &self.view_tree
    }

    /// This worker's own list of workers that an answer's list `list`
    /// counts as known by, if their digests are equal: its universe, or
    /// the workers it asked and itself.
    fn own(&self, list: List) -> &Tree<WorkerId> {
        match list {
            List::Universe | List::Losses => &self.universe_tree,
            List::View => &self.asked_tree,
        }
    }

    /// The digest of this worker's own list `list`.
    pub(super) fn own_digest(&self, list: List) -> Digest {
        match list {
            List::Losses => self.losses_tree.digest(),
            _ => self.own(list).digest(),
        }
    }

    /// Whether this worker has the list `need`: its own has that digest,
    /// or it took one in that does.
    fn knows(&self, need: &(List, Digest)) -> bool {
        self.taken.contains(need) || self.own_digest(need.0) == need.1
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

    /// Forgets the answer of `worker`, and that it waits for any list: it
    /// went, or another takes its place. A list fetched for it alone is
    /// still fetched, and counts for any answer that gives it later.
    pub(super) fn drop_answer(&mut self, worker: WorkerId) {
        let Some(answer) = self.answers.remove(&worker) else {
            return;
        };
        for need in &answer.needs {
            if let Some(waiting) = self.waiting.get_mut(need) {
                waiting.remove(&worker);
                if waiting.is_empty() {
                    self.waiting.remove(need);
                }
            }
        }
    }

    /// Fetches the list `need` from `worker`, unless it fetches it already,
    /// or its first view is not complete yet.
    fn want(&mut self, need: (List, Digest), worker: WorkerId) {
        if !self.complete || self.wanted.contains_key(&need) {
            return;
        }
        let fetch = match need.0 {
            List::Losses => Fetch::new(need.1, &self.losses_tree),
            list => Fetch::new(need.1, self.own(list)),
        };
        let Some(fetch) = fetch else {
            return;
        };
        let wanted = Wanted {
            from: worker,
            target: need.1,
            fetch,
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
                List::Losses => &mut ask.losses,
            };
            if slot.is_some() {
                continue;
            }
            let ranges = wanted.fetch.asks();
            if !ranges.is_empty() {
                let of = wanted.target;
                *slot = Some(Asked { of, ranges });
            }
        }
        let id = self.listing;
        for (to, ask) in asks {
            if ask.universe.is_some() || ask.view.is_some() || ask.losses.is_some() {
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

    /// Takes worker `from`'s reply naming ranges of its lists: of its
    /// universe, its view and its losses, those named of which the driver
    /// recorded.
    pub(super) fn take_lists(
        &mut self,
        from: WorkerId,
        universe: Option<Ranges>,
        view: Option<Ranges>,
        losses: Option<Ranges<Loss>>,
        out: &mut Vec<Output>,
    ) {
        let mut known = Vec::new();
        if let Some(r) = universe {
            let own: fn(&Pins) -> &Tree<WorkerId> = |p| &p.universe_tree;
            let take = |p: &mut Pins, w: Vec<WorkerId>, out: &mut Vec<Output>| {
                p.step(Input::Seen(w), out);
            };
            self.take_ranges(List::Universe, from, r, own, take, &mut known, out);
        }
        if let Some(r) = view {
            let own: fn(&Pins) -> &Tree<WorkerId> = |p| &p.asked_tree;
            let take = |p: &mut Pins, w: Vec<WorkerId>, out: &mut Vec<Output>| {
                p.ask_also(&w, out);
            };
            self.take_ranges(List::View, from, r, own, take, &mut known, out);
        }
        if let Some(r) = losses {
            // The driver recorded them, and told this machine of each.
            let own: fn(&Pins) -> &Tree<Loss> = |p| &p.losses_tree;
            let take = |_: &mut Pins, _: Vec<Loss>, _: &mut Vec<Output>| {};
            self.take_ranges(List::Losses, from, r, own, take, &mut known, out);
        }
        let mut workers = BTreeSet::new();
        for need in known {
            workers.extend(self.waiting.remove(&need).unwrap_or_default());
        }
        workers.extend(self.own_grown());
        self.recount(workers, out);
    }

    /// Takes the ranges `r` that `from` named of its list `list`, whose
    /// own copy here is `own`, taking in the keys each part names with
    /// `take` before the next part. Two lists fetched from one worker may
    /// have one digest by now, as one whose universe grew is fetched at
    /// what it is now: the reply goes to each, as it cannot tell which
    /// asked, and a range one of them did not ask about changes nothing
    /// there.
    #[allow(clippy::too_many_arguments)]
    fn take_ranges<K: Key>(
        &mut self,
        list: List,
        from: WorkerId,
        r: Ranges<K>,
        own: fn(&Pins) -> &Tree<K>,
        take: impl Fn(&mut Pins, Vec<K>, &mut Vec<Output>),
        known: &mut Vec<(List, Digest)>,
        out: &mut Vec<Output>,
    ) {
        let fetched: Vec<(List, Digest)> = (self.wanted.iter())
            .filter(|((l, _), w)| *l == list && w.from == from && w.target == r.of)
            .map(|(n, _)| *n)
            .collect();
        for need in fetched {
            self.take_ranges_of(need, from, r.clone(), own, &take, known, out);
        }
    }

    /// Takes the ranges `r` for the list `need`, as
    /// [`take_ranges`](Self::take_ranges) does.
    #[allow(clippy::too_many_arguments)]
    fn take_ranges_of<K: Key>(
        &mut self,
        need: (List, Digest),
        from: WorkerId,
        r: Ranges<K>,
        own: fn(&Pins) -> &Tree<K>,
        take: &impl Fn(&mut Pins, Vec<K>, &mut Vec<Output>),
        known: &mut Vec<(List, Digest)>,
        out: &mut Vec<Output>,
    ) {
        let list = need.0;
        // Taking the keys of the one before may have made this list one
        // this worker has.
        let Some(mut wanted) = self.wanted.remove(&need) else {
            return;
        };
        let mut changed = r.now != r.of;
        if !changed {
            for (range, part) in r.parts {
                match wanted.fetch.take(own(self), range, part) {
                    Ok(keys) if keys.is_empty() => {}
                    Ok(keys) => take(self, keys, out),
                    Err(Changed) => {
                        changed = true;
                        break;
                    }
                }
            }
        }
        if !changed && wanted.fetch.is_done() {
            self.taken.insert(need);
            known.push(need);
            return;
        }
        if !changed {
            self.wanted.insert(need, wanted);
            return;
        }
        match list {
            // Its universe or its losses grew since, and only grow: those
            // it has now count for its answer.
            List::Universe | List::Losses => match Fetch::new(r.now, own(self)) {
                Some(again) => {
                    wanted.target = r.now;
                    wanted.fetch = again;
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
                    self.drop_answer(from);
                    self.ask_each([from].iter(), out);
                }
                wanted.fetch.again();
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
            wanted.fetch.again();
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
                wanted.fetch.again();
            }
        }
        any
    }

    /// Whether this worker fetches a list from `worker`.
    pub(super) fn fetches_from(&self, worker: WorkerId) -> bool {
        self.wanted.values().any(|w| w.from == worker)
    }

    /// The workers whose answers wait for a list that this worker's own
    /// universe, the workers it asked, or its losses, have become; those
    /// lists are fetched no more.
    pub(super) fn own_grown(&mut self) -> BTreeSet<WorkerId> {
        let mut workers = BTreeSet::new();
        for list in [List::Universe, List::View, List::Losses] {
            let need = (list, self.own_digest(list));
            workers.extend(self.waiting.remove(&need).unwrap_or_default());
            self.wanted.remove(&need);
        }
        workers
    }

    /// What this worker asks of `worker` while it fetches lists from it,
    /// every range still due: for a search, which takes questions for
    /// asked as they come.
    #[cfg(test)]
    pub(crate) fn lists_asked(
        &self,
        worker: WorkerId,
    ) -> (Option<Asked>, Option<Asked>, Option<Asked>) {
        let mut asks = Asks::default();
        for ((list, _), w) in self.wanted.iter().filter(|(_, w)| w.from == worker) {
            let asked = Some(Asked {
                of: w.target,
                ranges: w.fetch.due(),
            });
            let slot = match list {
                List::Universe => &mut asks.universe,
                List::View => &mut asks.view,
                List::Losses => &mut asks.losses,
            };
            *slot = slot.take().or(asked);
        }
        (asks.universe, asks.view, asks.losses)
    }
}
