//! What a worker does as the stem changes: it learns of a change, pushes
//! what it holds (rule 6), reports, and drops what it no longer needs
//! (rule 13).

use super::*;

impl OutcomeModel {
    /// Worker `m` learns of the epochs up to `to`, and carries each change
    /// it may carry yet.
    pub(super) fn learn(&self, w: &mut World, m: u8, to: u8) {
        let node = &mut w.members[m as usize];
        node.epoch = node.epoch.max(to);
        self.carry_owed(w, m);
    }

    /// Worker `m` pushes for each change it learned of and has not pushed
    /// for: under the current rules only once it knows the change before
    /// complete, so that every push of that change has reached it.
    pub(super) fn carry_owed(&self, w: &mut World, m: u8) {
        loop {
            let node = &w.members[m as usize];
            if node.carried >= node.epoch {
                return;
            }
            let c = node.carried + 1;
            if self.defers() && c >= 2 && node.heard < c - 1 {
                return;
            }
            let node = &mut w.members[m as usize];
            node.carried = c;
            // A worker outside the set before has nothing to report.
            if self.stems[(c - 1) as usize] & bit(m) == 0 && node.done == c - 1 {
                node.done = c;
            }
            if node.lost.is_none() {
                self.carry(w, m, c);
            }
        }
    }

    /// Whether a certified change dropped lifetime `m`.
    pub(super) fn dropped(&self, w: &World, m: u8) -> bool {
        (1..=w.certified as usize)
            .any(|c| self.stems[c - 1] & bit(m) != 0 && self.stems[c] & bit(m) == 0)
    }

    /// Under the current rules, whether a push to `m` counts as taken
    /// without an answer: its worker died or lost its state, or it was
    /// declared dead and a certified change dropped it. A dead lifetime is
    /// taken as dropped when it dies (see the module's reductions).
    pub(super) fn unanswered(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        !n.alive || n.lost.is_some() || (n.declared && !n.later && self.dropped(w, m))
    }

    /// Whether the completion of the change to `c` counts lifetime `m` of
    /// the set before out, without its report. Under the current rules: as
    /// for [`Self::unanswered`], and a later lifetime is waited for unless
    /// a push of an earlier change did not reach it, since it then reports
    /// nothing more. Before: once it is over.
    pub(super) fn counts_out(&self, w: &World, m: u8, c: u8) -> bool {
        let n = &w.members[m as usize];
        if !self.current() {
            return self.outcomes() && n.gone();
        }
        !n.alive
            || n.lost.is_some()
            || (n.declared && self.dropped(w, m) && (!n.later || self.silenced(w, m, c)))
    }

    /// Whether a push of a change before `c` did not reach `m`, which then
    /// reports no change from `c` on, under the current rules.
    pub(super) fn silenced(&self, w: &World, m: u8, c: u8) -> bool {
        self.current()
            && self.mutant != OutcomeMutant::UnreachedReports
            && (1..c).any(|x| w.unreached[x as usize] & bit(m) != 0)
    }

    /// Worker `m` pushes `items` for the change to `c` to `to`, and waits
    /// for them to be taken.
    pub(super) fn push(&self, w: &mut World, m: u8, c: u8, to: u8, items: Batch) {
        // A push to a lifetime that is over counts as taken; the first
        // design waited for it. The current rules count it so only once
        // the lifetime was dropped or lost its state, and the report names
        // it.
        if w.members[to as usize].gone() && self.outcomes() {
            if !self.current() {
                return;
            }
            if self.unanswered(w, to) {
                w.members[m as usize].skipped[c as usize] |= bit(to);
                return;
            }
        }
        w.members[m as usize].pushing[c as usize] |= bit(to);
        if w.members[to as usize].alive {
            Self::send(w, m, to, Msg::Push(c, items));
        }
    }

    /// Worker `m` pushes what rule 6 says for the change to `c`.
    fn carry(&self, w: &mut World, m: u8, c: u8) {
        let before = (c - 1) as usize;
        let s0 = self.place(before);
        if self.stems[before] & bit(m) == 0 || s0 & bit(m) == 0 {
            return;
        }
        if self.mutant == OutcomeMutant::SkipPush {
            return;
        }
        let s1 = self.place(c as usize);
        let node = &w.members[m as usize];
        let mut sends = Vec::new();
        if self.outcomes() {
            if let Some((b, o)) = node.accepted[before] {
                for to in members(s1 & !bit(m)) {
                    sends.push((to, Item::Record(before as u8, b, o)));
                }
            }
            let used = node.known[..before].contains(&Some(Outcome::Used));
            for (j, k) in node.known.iter().enumerate().take(before) {
                let item = match k {
                    Some(Outcome::Used) => Item::UsedAt(j as u8),
                    None if !used && self.marks(node, j) => Item::Undecided(j as u8),
                    _ => continue,
                };
                for to in members(s1 & !s0) {
                    sends.push((to, item));
                }
            }
        } else if let Some(j) = node.pin {
            for to in members(s1 & !s0) {
                sends.push((to, Item::Pin(j)));
            }
        }
        for to in members(s1 & !bit(m)) {
            let mut items: Batch = [None; EPOCHS];
            for (slot, (_, item)) in items.iter_mut().zip(sends.iter().filter(|(r, _)| *r == to)) {
                *slot = Some(*item);
            }
            if items[0].is_some() {
                self.push(w, m, c, to, items);
            }
        }
    }

    /// Whether worker `m` may report the next change: it pushed for it,
    /// each push was taken, and it knows the change before complete. A
    /// worker that died or lost its state reports nothing more. When it
    /// reports is the search's choice: in the protocol its pushes of other
    /// objects may hold its report back as long.
    pub(super) fn may_report(&self, w: &World, m: u8) -> bool {
        let node = &w.members[m as usize];
        let c = node.done + 1;
        if !node.alive || node.lost.is_some() || c > node.carried {
            return false;
        }
        self.stems[(c - 1) as usize] & bit(m) != 0
            && node.pushing[c as usize] == 0
            && (c < 2 || node.heard >= c - 1)
            && !self.silenced(w, m, c)
    }

    /// Worker `m` reports the next change, and its report promises the
    /// completion's ballot for the outcome at the epoch before, unless it
    /// knows that outcome.
    pub(super) fn report(&self, w: &mut World, m: u8) {
        let node = &mut w.members[m as usize];
        node.done += 1;
        // It names the receivers its pushes counted as taken unanswered. A
        // report after the decree counts for nothing (rule 7).
        if w.complete < node.done {
            w.unreached[node.done as usize] |= node.skipped[node.done as usize];
        }
        let before = (node.done - 1) as usize;
        if self.done_promises() && self.place(before) & bit(m) != 0 && node.known[before].is_none()
        {
            node.promised[before] = node.promised[before].max(COMPLETION);
        }
        // The changes it carried since from outside the set before have
        // nothing to report.
        while node.done < node.carried && self.stems[node.done as usize] & bit(m) == 0 {
            node.done += 1;
        }
    }

    /// Whether worker `m` may drop something by rule 13: it is not in the
    /// object's first set at its own epoch, it knows the change that
    /// removed it complete, it pushed what it holds on, and it holds what
    /// was pushed to it: records, or outcomes at epochs whose first set
    /// does not hold it. Under the third design also a record of its own.
    pub(super) fn prunable(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        let e = n.epoch as usize;
        if !self.since_third()
            || !self.prunes
            || n.gone()
            || self.place(e) & bit(m) != 0
            || (n.heard as usize) < e
            || n.carried < n.epoch
            || n.pushing.iter().any(|&p| p != 0)
        {
            return false;
        }
        let own = self.drops_own();
        (0..e).any(|j| {
            !n.records[j].is_empty()
                || self.pushed_outcome(n, m, j)
                || (own && (n.accepted[j].is_some() || n.promised[j] != 0))
        })
    }

    /// Whether `n` holds an outcome at `j` that was pushed to it: one at an
    /// epoch whose first set does not hold it. One whose first set holds it
    /// stands for its own record there, which it keeps (rule 13).
    fn pushed_outcome(&self, n: &Member, m: u8, j: usize) -> bool {
        self.since_fourth() && n.known[j].is_some() && self.place(j) & bit(m) == 0
    }

    /// Worker `m` drops what [`Self::prunable`] names.
    pub(super) fn prune(&self, w: &mut World, m: u8) {
        let own = self.drops_own();
        let n = &mut w.members[m as usize];
        for j in 0..n.epoch as usize {
            if !n.records[j].is_empty() {
                n.records[j].clear();
                n.pruned |= bit(j as u8);
            }
            if self.pushed_outcome(n, m, j) {
                n.known[j] = None;
                n.pruned |= bit(j as u8);
            }
            if own && (n.accepted[j].is_some() || n.promised[j] != 0) {
                n.accepted[j] = None;
                n.promised[j] = 0;
                n.pruned |= bit(j as u8);
            }
        }
    }
}
