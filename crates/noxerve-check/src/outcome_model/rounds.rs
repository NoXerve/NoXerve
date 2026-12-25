//! Resolution rounds: who starts one, who stays out of one, and the two
//! phases as each member handles them.

use super::*;

impl OutcomeModel {
    /// The epoch that member `m` would resolve, if it may start a round.
    pub(super) fn to_resolve(&self, w: &World, m: u8) -> Option<u8> {
        let node = &w.members[m as usize];
        if !self.outcomes()
            || !node.alive
            || node.lost.is_some()
            || w.open.len() >= self.resolvers
            || w.open.iter().any(|r| r.by == m)
            || w.rounds >= self.rounds
            || self.place(node.epoch as usize) & bit(m) == 0
            || node.known.contains(&Some(Outcome::Used))
            || (!self.eager && self.conclusion(w, m).is_some())
        {
            return None;
        }
        let j = (0..node.epoch as usize).find(|&j| node.known[j].is_none())?;
        // Before the completion, only for a first use it holds, and once:
        // a refused resolver waits for the completion's ballot.
        let early = (node.heard as usize) <= j;
        if early && (node.held.is_empty() || w.early) {
            return None;
        }
        Some(j as u8)
    }

    /// The completion's value at `j`, as resolver `m` knows it, under the
    /// current rules: once the change after `j` is complete, if `m` is in
    /// the first set after `j`, took every push of that change, and enough
    /// of the first set at `j` are outside the out set that their reports
    /// are a read quorum. It is the outcome of the record with the largest
    /// ballot that a lifetime outside the out set pushed, its own counted,
    /// or `void` if none did: those reports are phase 1 of the
    /// completion's ballot. A record that a lifetime of the out set pushes
    /// late does not count, as rule 8 may have given `void` before it came.
    pub(super) fn decree_value(&self, w: &World, m: u8, j: usize) -> Option<Outcome> {
        let n = &w.members[m as usize];
        if !self.current()
            || (n.heard as usize) <= j
            || self.residual(w, j)
            || self.place(j + 1) & bit(m) == 0
            || w.unreached[j + 1] & bit(m) != 0
            || n.pruned & bit(j as u8) != 0
        {
            return None;
        }
        let reported = self.place(j) & !w.outs[j + 1];
        let own = n.accepted[j]
            .filter(|_| reported & bit(m) != 0)
            .map(|(b, o)| (m, b, o));
        let best = n.records[j]
            .iter()
            .copied()
            .filter(|(from, _, _)| reported & bit(*from) != 0)
            .chain(own)
            .filter(|(_, b, _)| *b < COMPLETION)
            .max_by_key(|(_, b, _)| *b);
        Some(best.map_or(Outcome::Void, |(_, _, o)| o))
    }

    /// Member `to` handles a round message at `j` under `b`: it stores the
    /// stem of `j + 1` first, and a round after the completion carries the
    /// decree, which it stores too if it knows the completion before.
    fn take_round(&self, w: &mut World, to: u8, j: u8, b: u8) {
        if w.members[to as usize].epoch <= j {
            self.learn(w, to, j + 1);
        }
        let node = &mut w.members[to as usize];
        if self.since_third() && b >= COMPLETION && node.heard == j {
            node.heard = j + 1;
            self.carry_owed(w, to);
        }
    }

    /// Whether member `to` stays out of a round at `j` under `ballot`;
    /// `decreed` if the round knows the completion's value.
    fn silent(&self, w: &World, to: u8, j: u8, ballot: u8, decreed: bool) -> bool {
        let node = &w.members[to as usize];
        let at = j as usize;
        if node.lost.is_some_and(|l| j <= l) && self.lost_silent() {
            return true;
        }
        // A round after the completion leaves out the lifetimes it counted
        // out, and their later ones, unless the outcome is theirs to give,
        // or, under the current rules, the round knows the completion's
        // value, which outranks what they accepted before it.
        let residual = self.residual(w, at) && self.mutant != OutcomeMutant::NoResidualAnswers;
        self.since_third()
            && self.mutant != OutcomeMutant::OutSetAnswers
            && ballot >= COMPLETION
            && w.outs[at + 1] & bit(to) != 0
            && !residual
            && !decreed
    }

    /// Member `to` handles phase 1 of the round under `b` at `j`. The
    /// resolver hears the answer if `heard`, and if it still runs the
    /// round: a message of a round given up is still handled.
    pub(super) fn resolve(&self, w: &mut World, to: u8, j: u8, b: u8, decreed: bool, heard: bool) {
        if self.silent(w, to, j, b, decreed) {
            return;
        }
        self.take_round(w, to, j, b);
        let at = j as usize;
        let node = &mut w.members[to as usize];
        // An equal ballot is the same round's: a copy is promised again. A
        // member that knows the outcome answers with it, and keeps no
        // promise.
        if node.known[at].is_none() {
            if b < node.promised[at] {
                if heard {
                    w.open.retain(|r| r.ballot != b);
                }
                return;
            }
            node.promised[at] = b;
        }
        let (known, accepted) = (node.known[at], node.accepted[at]);
        let s = self.place(at);
        let Some(r) = w.open.iter_mut().find(|r| r.ballot == b && heard) else {
            return;
        };
        r.promised |= bit(to);
        r.known = r.known.or(known);
        if let Some(a) = accepted
            && r.best.is_none_or(|x| a.0 > x.0)
        {
            r.best = Some(a);
        }
        if r.value.is_some() || r.promised.count_ones() < read_quorum(s) {
            return;
        }
        // A round that knows the completion's value takes it unless a
        // promise shows an acceptance above the completion's ballot.
        let above = r.best.filter(|(x, _)| *x > COMPLETION).map(|(_, o)| o);
        let value = match (self.mutant, r.decreed) {
            (OutcomeMutant::ResolveIgnoresAccepts, _) => r.known.unwrap_or(Outcome::Void),
            (m, Some(d)) if m != OutcomeMutant::DecreeValueIgnored => {
                r.known.or(above).unwrap_or(d)
            }
            _ => r.known.or(r.best.map(|(_, o)| o)).unwrap_or(Outcome::Void),
        };
        r.value = Some(value);
        let by = r.by;
        for m in members(s) {
            Self::send(w, by, m, Msg::Settle(j, b, value, decreed));
        }
    }

    /// Member `to` handles phase 2 of the round under `b` at `j`, as
    /// [`Self::resolve`] does phase 1.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn settle(
        &self,
        w: &mut World,
        to: u8,
        j: u8,
        b: u8,
        value: Outcome,
        decreed: bool,
        heard: bool,
    ) {
        if self.silent(w, to, j, b, decreed) {
            return;
        }
        self.take_round(w, to, j, b);
        let at = j as usize;
        let node = &mut w.members[to as usize];
        let other = node.known[at].is_some_and(|k| k != value) && self.since_third();
        if b < node.promised[at] || other {
            if heard {
                w.open.retain(|r| r.ballot != b);
            }
            return;
        }
        // A member that knows this outcome answers `settled` and stores
        // nothing more.
        if node.known[at].is_none() {
            node.promised[at] = b;
            node.accepted[at] = Some((b, value));
        }
        let (done, carried) = (node.done, node.carried > j);
        self.note_chosen(w, at);
        let next = j + 1;
        let others = self.place(at + 1) & !bit(to);
        let repush = self.since_third() && self.mutant != OutcomeMutant::SkipRepush;
        if repush && carried && done <= j {
            // Accepted after it pushed and before it reported: it pushes
            // the record again, and reports once it was taken.
            for r in members(others) {
                let mut items: Batch = [None; EPOCHS];
                items[0] = Some(Item::Record(j, b, value));
                self.push(w, to, next, r, items);
            }
        } else if self.rules == Rules::Shortcut && done > j {
            // Accepted after its report: pushed before it answers.
            for r in members(others) {
                let records = &mut w.members[r as usize].records[at];
                if !records.contains(&(to, b, value)) {
                    records.push((to, b, value));
                    records.sort_unstable();
                }
            }
        }
        let s = self.place(at);
        let Some(r) = w.open.iter_mut().find(|r| r.ballot == b && heard) else {
            return;
        };
        r.settled |= bit(to);
        if r.settled.count_ones() < write_quorum(s) {
            return;
        }
        let by = r.by;
        w.open.retain(|r| r.ballot != b);
        // The resolver tells the set at `j`, where strays drop their pins,
        // and its own: each member it reaches that knows no outcome there
        // takes this one, and one that knows another shows in the
        // property that outcomes agree.
        // The resolver stores it, also while its lifetime is declared dead,
        // as one that a push did not reach is, and then tells the others.
        let reach = s | self.place(w.members[by as usize].epoch as usize);
        Self::know(w, by, at, value);
        for m in members(reach & !bit(by)) {
            Self::send(w, by, m, Msg::Know(j, value));
        }
        self.settle_all(w);
    }
}
