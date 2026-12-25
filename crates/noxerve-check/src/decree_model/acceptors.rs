//! What one acceptor does: the freeze, phase 1 of a change's first
//! ballot, the transfer, and its answers to first uses (rules 6, 7, 9
//! and 13).

use super::*;

impl DecreeModel {
    /// Member `m` learns of the stem at `epoch`, and from then on votes
    /// for no first use before it (the freeze).
    pub(super) fn learn(&self, w: &mut World, m: u8, epoch: u8) {
        let n = &mut w.members[m as usize];
        n.epoch = n.epoch.max(epoch);
        self.carry_owed(w, m);
    }

    /// Member `m` learns of every completion up to that of the change to
    /// `c`, in order.
    pub(super) fn hear_to(&self, w: &mut World, m: u8, c: u8) {
        while w.members[m as usize].heard < c.min(w.complete) {
            self.hear(w, m);
        }
    }

    /// Member `m` learns of the next completion. As it does, it computes
    /// whether that first ballot is settled and, as a receiver the decree
    /// does not name, its value by VFindSafe, which it votes for there.
    pub(super) fn hear(&self, w: &mut World, m: u8) {
        let c = w.members[m as usize].heard + 1;
        let (reported, unreached) = (w.reported[c as usize], w.unreached[c as usize]);
        let n = &w.members[m as usize];
        let settled = n.settled;
        let receiver = self.place(c as usize) & bit(m) != 0 && n.acts();
        let named = unreached & bit(m) != 0 && self.mutant != DecreeMutant::UnreachedComputes;
        let mut transfer = None;
        if receiver {
            transfer = Some(Transfer::Unknown);
            if !named {
                let all = self.mutant == DecreeMutant::OtherReadSet;
                let counted = if all { Set::MAX } else { reported };
                let t = self.vfind(c, counted, &n.replies[c as usize], settled);
                let truth = self.vfind(
                    c,
                    reported,
                    &w.snaps[c as usize],
                    self.settled_by_definition(w, c - 1),
                );
                if t != truth {
                    w.broken |= UNLIKE;
                }
                transfer = Some(t);
            }
        }
        let j0 = below(settled, c);
        let settles = self.settles(c, j0, reported, unreached, true);
        let n = &mut w.members[m as usize];
        n.heard = c;
        n.transfer[c as usize] = transfer;
        if settles {
            n.settled |= bit(c);
        }
        if let Some(Transfer::Value(v)) = transfer {
            let first = Ballot::first(c);
            if n.decision.is_none() && n.promised_at_most(first) {
                self.cast(w, m, first, v);
            }
        }
        self.carry_owed(w, m);
    }

    /// The epochs a phase 1 for the change to `c` reads, as `settled`
    /// gives them: from the latest settled first ballot up to `c - 1`.
    pub(super) fn region(settled: Set, c: u8) -> std::ops::Range<u8> {
        below(settled, c)..c
    }

    /// Whether `m` reports for the change to `c`: it is in the stem set
    /// before it, or in a first set of the region that change reads.
    fn reports_for(&self, w: &World, m: u8, c: u8) -> bool {
        self.stems[c as usize - 1] & bit(m) != 0
            || Self::region(w.members[m as usize].settled, c)
                .any(|j| self.place(j as usize) & bit(m) != 0)
    }

    /// Member `m` runs phase 1 of every first ballot it owes: of the
    /// change to `c` once it knows of it and knows the change before
    /// complete. It promises that ballot and pushes its reply.
    pub(super) fn carry_owed(&self, w: &mut World, m: u8) {
        loop {
            let n = &w.members[m as usize];
            let c = n.carried + 1;
            if c as usize >= self.stems.len() || n.epoch < c || n.heard + 1 < c || !n.acts() {
                return;
            }
            if self.reports_for(w, m, c) {
                self.carry(w, m, c);
            }
            w.members[m as usize].carried = c;
        }
    }

    fn carry(&self, w: &mut World, m: u8, c: u8) {
        let receivers = self.place(c as usize) & !bit(m);
        let n = &w.members[m as usize];
        let mut reply = Reply {
            decision: n.decision,
            ..Reply::default()
        };
        if self.mutant == DecreeMutant::DecisionUnsaid {
            reply.decision = None;
        }
        if n.decision.is_none() {
            let mut epochs = Self::region(n.settled, c);
            if self.mutant == DecreeMutant::RegionNotRead {
                epochs = c - 1..c;
            }
            for j in epochs {
                if self.place(j as usize) & bit(m) != 0 {
                    reply.votes[j as usize] = n.votes[j as usize];
                }
            }
        }
        let skip: Set = members(receivers)
            .filter(|&r| self.unreachable(w, r))
            .fold(0, |a, r| a | bit(r));
        let push = !reply.is_empty() && self.mutant != DecreeMutant::SkipPush;
        let n = &mut w.members[m as usize];
        if self.mutant != DecreeMutant::NoPromise && n.promised_at_most(Ballot::first(c)) {
            n.promise = Some(Ballot::first(c));
        }
        n.owes |= bit(c);
        if self.place(c as usize) & bit(m) != 0 {
            n.replies[c as usize].push((m, reply));
            n.replies[c as usize].sort_unstable();
        }
        if push {
            n.pushing[c as usize] |= receivers & !skip;
            n.skipped[c as usize] |= receivers & skip;
        }
        let snaps = &mut w.snaps[c as usize];
        if let Err(at) = snaps.binary_search(&(m, reply)) {
            snaps.insert(at, (m, reply));
        }
        if push {
            for r in members(receivers & !skip) {
                Self::send(w, m, r, Msg::Push(c, reply));
            }
        }
    }

    /// The change member `m` may report done for now, if any.
    pub(super) fn reportable(&self, w: &World, m: u8) -> Option<u8> {
        let n = &w.members[m as usize];
        let c = n.carried;
        let owed = n.owes & bit(c) != 0 && n.done < c;
        (n.acts() && owed && n.pushing[c as usize] == 0 && w.complete < c).then_some(c)
    }

    /// The pushes waiting for `m` count as taken, and each pusher's
    /// report names it.
    pub(super) fn give_up_pushes(w: &mut World, m: u8) {
        for n in w.members.iter_mut() {
            for (p, skipped) in n.pushing.iter_mut().zip(n.skipped.iter_mut()) {
                if *p & bit(m) != 0 {
                    *p &= !bit(m);
                    *skipped |= bit(m);
                }
            }
        }
    }

    /// Member `m` stores a pushed reply, and the push is taken.
    pub(super) fn take_push(w: &mut World, from: u8, m: u8, c: u8, reply: Reply) {
        let r = &mut w.members[m as usize].replies[c as usize];
        if !r.contains(&(from, reply)) {
            r.push((from, reply));
            r.sort_unstable();
        }
        w.members[from as usize].pushing[c as usize] &= !bit(m);
    }

    /// Member `m`'s answer to a first use at epoch `e`, or `None` if it
    /// holds the request. It votes for the first use where its first
    /// ballot is free (rule 7).
    fn first_use(&self, w: &mut World, m: u8, e: u8) -> Option<Answer> {
        let n = &w.members[m as usize];
        if let Some(d) = n.decision {
            return Some(Answer::Decided(d));
        }
        if n.epoch > e {
            return Some(Answer::Newer(n.epoch));
        }
        if e > 0 && n.heard < e {
            return None;
        }
        if let Some((b, v)) = n.votes[e as usize] {
            return Some(Answer::Voted(b, v));
        }
        let t = if e == 0 {
            Some(Transfer::Free)
        } else {
            n.transfer[e as usize]
        };
        let first = Ballot::first(e);
        if t == Some(Transfer::Free) && n.promised_at_most(first) {
            let v = self.place(e as usize);
            self.cast(w, m, first, v);
            return Some(Answer::Voted(first, v));
        }
        None
    }

    /// Client `i` takes member `m`'s answer.
    fn answer(&self, w: &mut World, i: u8, m: u8, a: Answer) {
        let Client::Running(e, answers) = &mut w.clients[i as usize] else {
            return;
        };
        let e = *e;
        let set = self.place(e as usize);
        match a {
            Answer::Decided(d) => {
                Self::learned(w, d);
                w.clients[i as usize] = Client::Ended;
            }
            Answer::Newer(k) if k > e => {
                w.clients[i as usize] = Client::Running(k, Vec::new());
                for to in members(self.place(k as usize)) {
                    Self::send(w, 10 + i, to, Msg::First(i, k));
                }
            }
            Answer::Newer(_) => {}
            Answer::Voted(b, v) => {
                answers.retain(|(x, ..)| *x != m);
                answers.push((m, b, v));
                answers.sort_unstable();
                let same = answers
                    .iter()
                    .filter(|(_, x, y)| (*x, *y) == (b, v))
                    .count();
                if same as u32 >= write_quorum(set) {
                    Self::learned(w, v);
                    w.clients[i as usize] = Client::Ended;
                    if b == Ballot::first(e) && v == set {
                        w.used = true;
                    }
                    // Its `used` notice (rule 9).
                    for to in members(set) {
                        Self::send(w, 10 + i, to, Msg::Know(v));
                    }
                }
            }
        }
    }

    fn learned(w: &mut World, v: Set) {
        if let Err(at) = w.learned.binary_search(&v) {
            w.learned.insert(at, v);
        }
    }

    /// Member `m` handles a first use at `e` of client `i`: it answers,
    /// or holds it.
    pub(super) fn handle_first(&self, w: &mut World, m: u8, i: u8, e: u8) {
        if !matches!(w.clients[i as usize], Client::Running(x, _) if x == e) {
            return;
        }
        if w.members[m as usize].epoch < e {
            self.learn(w, m, e);
        }
        self.hear_to(w, m, e);
        match self.first_use(w, m, e) {
            Some(a) => self.answer(w, i, m, a),
            None => w.members[m as usize].held.push(i),
        }
    }

    /// Member `m` answers the first uses it holds that it can answer now.
    pub(super) fn settle_held(&self, w: &mut World, m: u8) {
        let held = std::mem::take(&mut w.members[m as usize].held);
        for i in held {
            let Client::Running(e, _) = w.clients[i as usize] else {
                continue;
            };
            match self.first_use(w, m, e) {
                Some(a) => self.answer(w, i, m, a),
                None => w.members[m as usize].held.push(i),
            }
        }
    }

    pub(super) fn settle_all(&self, w: &mut World) {
        for m in members(self.all()) {
            if w.members[m as usize].acts() {
                self.carry_owed(w, m);
                self.settle_held(w, m);
            }
        }
    }

    /// Whether member `m` holds a vote that rule 13 lets it drop: one at
    /// an epoch below a first ballot it computed as settled.
    pub(super) fn prunable(w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        n.acts() && (0..EPOCHS).any(|j| n.votes[j].is_some() && n.settled >> (j + 1) != 0)
    }

    pub(super) fn prune(w: &mut World, m: u8) {
        let n = &mut w.members[m as usize];
        let settled = n.settled;
        for (j, vote) in n.votes.iter_mut().enumerate() {
            if settled >> (j + 1) != 0 {
                *vote = None;
            }
        }
    }
}
