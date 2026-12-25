//! A member that left keeps detecting the failures of the members it still
//! has messages for, and only theirs: the caller learns of one that stopped
//! from a verdict, as it would before it left, and need not wait for it.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{Membership, Output};

impl Membership {
    /// From now on watches `members`, in place of those it watched before.
    /// Once this member has left, it probes the watched members of its view
    /// in turn, asks helpers about one that does not answer, and gives the
    /// verdict on one it suspects, as it did before it left. It probes no
    /// other member and exchanges no list. A member that has not left
    /// probes every member anyway.
    pub fn watch(&mut self, members: BTreeSet<WorkerId>) -> Output {
        self.init();
        self.probes.retain(|_, p| members.contains(&p.target));
        self.watching = members;
        self.take_output()
    }

    /// One round of a member that left and watches some: the verdicts on
    /// the watched suspects that are due, the probes under way, a check
    /// before a verdict, and the next watched member's probe when it is due.
    pub(super) fn watch_round(&mut self) {
        self.own_progress();
        let suspects: Vec<WorkerId> = (self.suspects.keys().copied())
            .filter(|id| self.watching.contains(id))
            .collect();
        for id in suspects {
            self.verdict(id);
        }
        for s in self.suspects.values_mut() {
            s.counted = false;
        }
        self.run_probes();
        if let Some(target) = self.next_urgent() {
            self.probe(target, false);
        }
        if self.round >= self.next_probe {
            self.next_probe = self.round + 1 + u64::from(self.health);
            if let Some(target) = self.next_watched() {
                self.probe(target, false);
            }
        }
    }

    /// The watched member of the view after the one probed last, in the
    /// order of their ids.
    fn next_watched(&mut self) -> Option<WorkerId> {
        let in_view = |id: &&WorkerId| self.members.get(id).is_some_and(|r| r.status.in_view());
        let after = self.watched_last;
        let later = self.watching.iter().filter(|&&id| Some(id) > after);
        let next = later.chain(&self.watching).find(in_view).copied();
        self.watched_last = next;
        next
    }
}
