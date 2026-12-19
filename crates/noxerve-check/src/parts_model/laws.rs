//! What the model assumes of losses, and how it checks progress.

use super::*;

/// Rounds of deliveries and ticks in which everything has to end once no
/// fault happens any more.
const SETTLES: usize = 60;

impl PartsModel {
    fn holds_state(&self, w: &World, id: WorkerId) -> bool {
        let n = self.node(id);
        n.is_some_and(|n| !w.nodes[n].decider.is_recovering())
    }

    /// Whether the deciders `d` decide: a majority is installed; or the only
    /// one, and it was handed the part.
    pub(super) fn is_present(&self, w: &World, d: &Deciders) -> bool {
        match d.members[..] {
            [_] => w.installed(d) == 1 && self.is_handed(w, d),
            _ => w.installed(d) >= d.majority(),
        }
    }

    /// Whether a majority of those before the single deciders `d` stored
    /// the hand-over to it, at some time, so that it may have opened.
    fn is_handed(&self, w: &World, d: &Deciders) -> bool {
        let before = d.number.checked_sub(1).and_then(|n| w.sets.get(&n));
        let Some(before) = before.map(|m| Deciders::new(d.number - 1, m.iter().copied())) else {
            return true;
        };
        let stored =
            (w.handed.iter()).filter(|&&(number, o)| number == d.number && o != d.members[0]);
        let stored = stored.filter(|&&(_, o)| before.holds(o)).count();
        stored + usize::from(before.holds(d.members[0])) >= before.majority()
    }

    /// The deciders in use: those that any worker is one of, and those of a
    /// move that is sealed.
    fn in_use(w: &World) -> Vec<Deciders> {
        let held = w.nodes.iter().filter_map(|n| n.decider.held());
        let of = |h: &Held| {
            let next = h.sealed.as_ref().map(|s| s.to.iter().copied());
            let next = next.map(|to| Deciders::new(h.deciders.number + 1, to));
            [Some(h.deciders.clone()), next]
        };
        let sets = held.flat_map(of).flatten();
        sets.chain([w.present.clone()]).collect()
    }

    /// Whether worker `id` can lose its state: of the deciders in use,
    /// enough others know theirs.
    pub(super) fn bears(&self, w: &World, id: WorkerId) -> bool {
        let spare = |d: &Deciders| {
            if !d.holds(id) {
                return true;
            }
            if d.members.len() == 1 {
                // Once a majority stored the hand-over, it may have opened,
                // whoever still knows of the hand-over.
                return *d != w.present && !self.is_handed(w, d);
            }
            let others = d.members.iter().filter(|&&o| o != id);
            let others = others.filter(|&&o| self.holds_state(w, o));
            others.count() >= d.members.len().div_ceil(2)
        };
        self.any_loss || Self::in_use(w).iter().all(spare)
    }

    /// Whether a part waits for an operator: its only decider lost its
    /// state, and a majority of those before it stored, at some time, that
    /// it has the part. It can lose the state only before that, and did not
    /// open; but who finds the hand-over later can't tell.
    pub(super) fn waits_for_good(&self, w: &World) -> bool {
        let lost = (1..=self.workers).filter(|&id| !self.holds_state(w, id));
        let alone = |id| {
            let in_use = Self::in_use(w).into_iter();
            in_use.filter(move |d| d.members == [id])
        };
        (lost.flat_map(alone)).any(|d| d.number > 0 && self.is_handed(w, &d))
    }

    /// Whether workers `a` and `b` play the same part so far: with their
    /// names swapped, `w` is the same state.
    pub(super) fn are_twins(&self, w: &World, a: WorkerId, b: WorkerId) -> bool {
        let named = |id: WorkerId| {
            let in_task = |t: &Task| match t {
                Task::Use(set) => set.contains(&id),
                Task::Read => false,
                Task::Move(Change::Swap(out, add)) => id == *out || id == *add,
                Task::Move(Change::Add(one) | Change::Leave(one) | Change::Only(one)) => id == *one,
            };
            self.tasks.iter().any(in_task)
        };
        let (Some(x), Some(y)) = (self.node(a), self.node(b)) else {
            return false;
        };
        let (x, y) = (&w.nodes[x], &w.nodes[y]);
        // Nobody recorded a recovery of one that never restarted.
        let fresh = |n: &Node| n.decider.incarnation() == 1 && n.recovery.is_none();
        let both = |out: Outgoing| {
            let asked = |id| out.iter().any(|(to, _)| *to == id);
            asked(a) && asked(b)
        };
        // Those that an operation still asks have not answered it.
        let moves = |m: &Move| m.is_open() || both(m.resend());
        let unheard = |r: &Run| match r {
            Run::Idle | Run::Over | Run::Killed => true,
            Run::Moving { op, help, .. } => moves(op) && help.as_ref().is_none_or(moves),
            Run::Deciding { op, help, .. } => both(op.resend()) && help.as_ref().is_none_or(moves),
        };
        let sent = |to: WorkerId| {
            let all = w.net.iter().map(|(_, e)| e).filter(move |e| e.to == to);
            let mut all: Vec<_> = all.map(|e| (e.from, &e.request)).collect();
            all.sort_by_cached_key(|one| {
                let mut h = DefaultHasher::new();
                one.hash(&mut h);
                h.finish()
            });
            all
        };
        self.start.contains(&a) == self.start.contains(&b)
            && !named(a)
            && !named(b)
            && fresh(x)
            && fresh(y)
            && x.decider.durable() == y.decider.durable()
            && x.ops == y.ops
            && w.runs.iter().all(unheard)
            && sent(a) == sent(b)
    }

    /// Runs `w` on without faults: every message arrives, everybody takes
    /// rounds, and a worker that missed an install hears of it. `cut` is cut
    /// off. Returns whether all that is under way ends.
    pub(super) fn runs_on(&self, w: &mut World, cut: Option<WorkerId>) -> bool {
        for round in 0..SETTLES {
            // Requests that beget requests without end are a livelock.
            let mut most = 100_000;
            while let Some((_, e)) = w.net.first().cloned() {
                most -= 1;
                if most == 0 {
                    return false;
                }
                w.net.remove(0);
                if cut.is_none_or(|c| e.from != c && e.to != c) {
                    self.deliver(w, e, false);
                }
            }
            let under_way = |r: &Run| matches!(r, Run::Moving { .. } | Run::Deciding { .. });
            let reading = |n: usize| {
                let Node {
                    decider, recovery, ..
                } = &w.nodes[n];
                let waits = |r: &Recovery| decider.is_recovering() || !r.finds_nobody();
                cut != Some(n as WorkerId + 1) && recovery.as_ref().is_some_and(waits)
            };
            let reads = (0..w.nodes.len()).any(reading);
            if round > 0 && !reads && !w.runs.iter().any(under_way) {
                return true;
            }
            let newest = self.newest(w);
            for n in 0..w.nodes.len() {
                self.hear(w, n, &newest);
                let present = w.present.clone();
                self.hear(w, n, &present);
            }
            let runners = RUNNERS..=RUNNERS + self.tasks.len() as WorkerId;
            for id in (1..=self.workers).chain(runners) {
                if cut != Some(id) && w.is_busy(id) && w.waits_on_nothing(id) {
                    self.tick(w, id);
                }
            }
        }
        false
    }

    /// Whether all that is under way in `w` ends, once no fault happens any
    /// more; or the part [waits for good](Self::waits_for_good), since its
    /// only next decider lost its state, and a majority of those before it
    /// stored the hand-over. Then that one reports it, and all ends and the
    /// part opens once it has its state back.
    pub fn settles(&self, w: &World) -> bool {
        let mut w = w.clone();
        if self.runs_on(&mut w, None) {
            return true;
        }
        let reports = |n: &Node| n.recovery.as_ref().is_some_and(|r| r.is_unavailable());
        self.waits_for_good(&w) && w.nodes.iter().any(reports) && self.returns(&w)
    }

    /// Whether all that is under way in `w` ends, and the part opens, once
    /// the only next decider restarts with the state it lost.
    fn returns(&self, w: &World) -> bool {
        let mut w = w.clone();
        for n in 0..w.nodes.len() {
            let id = n as WorkerId + 1;
            let node = &mut w.nodes[n];
            if !node.decider.is_recovering() {
                continue;
            }
            if let Some(kept) = node.kept.take() {
                let incarnation = node.decider.incarnation() + 1;
                node.decider = Decider::from_durable(id, incarnation, kept);
                node.recovery = None;
                w.net.retain(|(_, e)| e.from != id);
            }
        }
        !self.waits_for_good(&w) && self.opens(&w) && self.runs_on(&mut w, None)
    }

    /// Whether the part can still be installed and open: with every user
    /// and mover gone, and all their messages, one new user that starts from
    /// the newest set it may hear of decides a name never used. So it does
    /// while any one worker is cut off without which the others are a
    /// majority of all deciders in use, and of the deciders that decide a
    /// majority still holds the part: a member that never got it can only
    /// read it from those.
    pub fn opens(&self, w: &World) -> bool {
        let in_use = Self::in_use(w);
        let spared = |&c: &WorkerId| {
            let enough = |d: &Deciders| {
                let rest = d.members.iter().filter(|&&o| o != c);
                rest.filter(|&&o| self.holds_state(w, o)).count() >= d.majority()
            };
            let present = &w.present;
            let holds = |&&o: &&WorkerId| {
                let n = self.node(o).map(|n| &w.nodes[n].decider);
                n.and_then(Decider::held)
                    .is_some_and(|h| h.deciders.number >= present.number)
            };
            let rest = present.members.iter().filter(|&&o| o != c);
            let held = rest.filter(holds).count() >= present.majority();
            held && in_use.iter().all(enough)
        };
        let cuts = (1..=self.workers).filter(spared).map(Some);
        cuts.chain([None]).all(|cut| {
            let mut w = w.clone();
            w.runs.fill(Run::Killed);
            w.net.retain(|(_, e)| e.from < RUNNERS);
            let probe = self.tasks.len();
            let newest = self.newest(&w);
            self.start(&mut w, probe, newest);
            // A hand-over may reach a majority of those before after the
            // only next decider lost its state, before they heard of it:
            // then the part waits for an operator, as after a later loss.
            self.runs_on(&mut w, cut) || self.waits_for_good(&w) && self.returns(&w)
        })
    }
}
