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
            [one] => w.installed(d) == 1 && self.was_handed(w, one, d.number),
            _ => w.installed(d) >= d.majority(),
        }
    }

    /// Whether a majority of the deciders before `number` stored that `one`
    /// decides alone under that number: from then on nobody else can say
    /// what it did.
    fn was_handed(&self, w: &World, one: WorkerId, number: u64) -> bool {
        let before = number.checked_sub(1).and_then(|n| w.sets.get(&n));
        let Some(before) = before.map(|m| Deciders::new(number - 1, m.iter().copied())) else {
            return true;
        };
        let stored = |&&o: &&WorkerId| {
            let Some(n) = self.node(o).filter(|_| o != one) else {
                return false;
            };
            let decider = &w.nodes[n].decider;
            let later = decider
                .place()
                .deciders()
                .is_some_and(|d| d.number >= number);
            let handed = |h: &Held| h.deciders.number + 1 == number && h.handed_over.is_some();
            later || decider.held().is_some_and(handed)
        };
        let others = before.members.iter().filter(stored).count();
        others + usize::from(before.holds(one)) >= before.majority()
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
                return *d != w.present && !self.was_handed(w, id, d.number);
            }
            let others = d.members.iter().filter(|&&o| o != id);
            let others = others.filter(|&&o| self.holds_state(w, o));
            others.count() >= d.members.len().div_ceil(2)
        };
        self.any_loss || Self::in_use(w).iter().all(spare)
    }

    /// Whether a part waits for an operator: its only decider lost its
    /// state, and those before it stored that it has the part. It can lose
    /// the state only before that, and did not open; but who finds the
    /// hand-over later can't tell.
    pub(super) fn waits_for_good(&self, w: &World) -> bool {
        let lost = (1..=self.workers).filter(|&id| !self.holds_state(w, id));
        let alone = |id| {
            let next = Self::in_use(w)
                .into_iter()
                .filter(move |d| d.members == [id]);
            next.map(move |d| (id, d.number))
        };
        (lost.flat_map(alone)).any(|(id, number)| number > 0 && self.was_handed(w, id, number))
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
            while let Some((_, e)) = w.net.first().cloned() {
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
    /// and mover gone, and all their messages, one new user decides a name
    /// never used. So it does while any one worker is cut off without which
    /// the others are a majority of all deciders in use.
    pub fn opens(&self, w: &World) -> bool {
        let in_use = Self::in_use(w);
        let spared = |&c: &WorkerId| {
            let enough = |d: &Deciders| {
                let rest = d.members.iter().filter(|&&o| o != c);
                rest.filter(|&&o| self.holds_state(w, o)).count() >= d.majority()
            };
            in_use.iter().all(enough)
        };
        let cuts = (1..=self.workers).filter(spared).map(Some);
        cuts.chain([None]).all(|cut| {
            let mut w = w.clone();
            w.runs.fill(Run::Killed);
            w.net.retain(|(_, e)| e.from < RUNNERS);
            let probe = self.tasks.len();
            let newest = self.newest(&w);
            self.start(&mut w, probe, newest);
            self.runs_on(&mut w, cut)
        })
    }
}
