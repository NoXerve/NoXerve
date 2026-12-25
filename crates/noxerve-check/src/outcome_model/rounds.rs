//! The two phases of a resolution round, as each member handles them.

use super::*;

impl OutcomeModel {
    /// Member `to` handles phase 1 of the round under `b` at `j`. The
    /// resolver hears the answer if `heard`, and if it still runs the
    /// round: a message of a round given up is still handled.
    pub(super) fn resolve(&self, w: &mut World, to: u8, j: u8, b: u8, heard: bool) {
        if self.silent(w, to, j, b) {
            return;
        }
        if w.members[to as usize].epoch <= j {
            self.learn(w, to, j + 1);
        }
        let at = j as usize;
        let node = &mut w.members[to as usize];
        // An equal ballot is the same round's: a copy is promised again.
        if b < node.promised[at] {
            if heard {
                w.open.retain(|r| r.ballot != b);
            }
            return;
        }
        node.promised[at] = b;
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
        let value = match self.mutant {
            OutcomeMutant::ResolveIgnoresAccepts => r.known.unwrap_or(Outcome::Void),
            _ => r.known.or(r.best.map(|(_, o)| o)).unwrap_or(Outcome::Void),
        };
        r.value = Some(value);
        let by = r.by;
        for m in members(s) {
            Self::send(w, by, m, Msg::Settle(j, b, value));
        }
    }

    /// Member `to` handles phase 2 of the round under `b` at `j`, as
    /// [`Self::resolve`] does phase 1.
    pub(super) fn settle(&self, w: &mut World, to: u8, j: u8, b: u8, value: Outcome, heard: bool) {
        if self.silent(w, to, j, b) {
            return;
        }
        if w.members[to as usize].epoch <= j {
            self.learn(w, to, j + 1);
        }
        let at = j as usize;
        let node = &mut w.members[to as usize];
        let other = node.known[at].is_some_and(|k| k != value) && self.current();
        if b < node.promised[at] || other {
            if heard {
                w.open.retain(|r| r.ballot != b);
            }
            return;
        }
        node.promised[at] = b;
        node.accepted[at] = Some((b, value));
        let (done, carried) = (node.done, node.epoch > j);
        self.note_chosen(w, at);
        let next = j + 1;
        let others = self.place(at + 1) & !bit(to);
        if self.current() && carried && done <= j {
            // Accepted after it carried and before it reported: it pushes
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
                records.retain(|(x, _, _)| *x != to);
                records.push((to, b, value));
                records.sort_unstable_by_key(|x| x.0);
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
        // and its own.
        let reach = s | self.place(w.members[by as usize].epoch as usize) | bit(by);
        for m in members(reach) {
            let n = &mut w.members[m as usize];
            if n.alive && n.lost.is_none() {
                n.known[at] = Some(value);
            }
        }
        self.settle_all(w);
    }
}
