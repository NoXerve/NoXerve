//! Pre-votes that wait at a voter until it can grant.
//!
//! A voter that refuses a pre-vote because another member holds the hold
//! keeps it open, as long as the candidate keeps it open and its link to
//! the voter lasts. Once the voter can grant, it answers the same pre-vote
//! again, now with a yes, and to one waiter at a time: the best-ranked by
//! the hold's succession order. That order compares two members by their
//! worker ids, the group's salt and the hold's name alone, so every voter
//! ranks the same waiters alike, whatever its view and whatever it learns
//! late. The member named waits for nothing more: it asks for the grant,
//! and the voter names nobody worse until it holds, withdraws, its link
//! closes, or it asks again. A better-ranked member that asks is named at
//! once: so the voters that a member reaches all come to name the best
//! one, and a split of the first answers resolves.

use std::collections::BTreeMap;

use noxerve_placement::{GroupSalt, View, WorkerId, place};

use super::{HoldReply, HoldRequest, HoldVoter, Refusal, RoundId, VoterDurable};

/// The waiting pre-votes of one voter, and the member it named.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Waiting {
    /// The order, if set; by worker id otherwise.
    ranking: Option<(GroupSalt, Vec<u8>)>,
    /// The open pre-votes, by candidate: round and state version.
    open: BTreeMap<WorkerId, (RoundId, u64)>,
    /// The member this voter last said yes to, until that one holds, goes
    /// or asks again.
    named: Option<WorkerId>,
}

impl Waiting {
    /// A stored state: a member that the voter named holds now.
    pub(super) fn stored(&mut self, durable: VoterDurable) {
        if !durable.released && durable.holder.map(|h| h.worker) == self.named {
            self.named = None;
        }
    }

    /// The best-ranked of `among`, which is not empty.
    fn best(&self, among: Vec<WorkerId>) -> WorkerId {
        match &self.ranking {
            Some((salt, name)) => {
                let view = View::new(0, among);
                place(salt, &view, b"noxerve hold", name, 1)[0]
            }
            None => among.into_iter().min().expect("a waiter"),
        }
    }
}

impl HoldVoter {
    /// Ranks waiting candidates by the succession order of the hold `name`
    /// in a group with salt `salt`.
    pub fn with_ranking(mut self, salt: GroupSalt, name: &[u8]) -> Self {
        self.waiting.ranking = Some((salt, name.to_vec()));
        self
    }

    /// Whether `a` ranks before `b` in the order of the waiters.
    pub(super) fn ranks_before(&self, a: WorkerId, b: WorkerId) -> bool {
        self.waiting.best(vec![a, b]) == a
    }

    /// The member the voter named last: it said yes to it, and says yes to
    /// nobody else until that member holds, goes or asks again.
    pub fn named(&self) -> Option<WorkerId> {
        self.waiting.named
    }

    /// The candidates whose pre-votes wait here.
    pub fn waiting(&self) -> impl Iterator<Item = WorkerId> + '_ {
        self.waiting.open.keys().copied()
    }

    /// Takes in a pre-vote from `from` and the reply that
    /// [`vote`](Self::vote) gave it: a pre-vote refused because another
    /// member holds the hold, or because the voter named another, stays
    /// open, and one answered yes names its candidate. A new pre-vote of
    /// the member named ends the naming first: it asks again, so its last
    /// attempt failed.
    pub fn take_pre_vote(&mut self, from: WorkerId, request: &HoldRequest, reply: &HoldReply) {
        let &HoldRequest::PreVote { round, version } = request else {
            return;
        };
        if self.waiting.named == Some(from) {
            self.waiting.named = None;
        }
        match reply {
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { .. }),
                ..
            } => {
                self.waiting.open.insert(from, (round, version));
            }
            // A yes names it.
            HoldReply::PreVote { refusal: None, .. } => {
                self.waiting.open.remove(&from);
                self.waiting.named = Some(from);
            }
            _ => {
                self.waiting.open.remove(&from);
            }
        }
    }

    /// The pre-vote of `from` waits no more: it withdrew it, or its link
    /// to this voter closed. A member named is named no more.
    pub fn withdraw(&mut self, from: WorkerId) {
        self.waiting.open.remove(&from);
        if self.waiting.named == Some(from) {
            self.waiting.named = None;
        }
    }

    /// The second answer that is due now, if any: once the voter can grant
    /// and names nobody, a yes to the best-ranked waiting pre-vote it can
    /// grant. Call it after every change of the voter's state, verdicts and
    /// lifetimes included, and after [`withdraw`](Self::withdraw).
    pub fn due(&mut self) -> Option<(WorkerId, HoldReply)> {
        if self.waiting.named.is_some() {
            return None;
        }
        let open = &self.waiting.open;
        let can: Vec<WorkerId> = (open.iter())
            .filter(|&(&w, &(_, version))| self.check(w, version).is_ok())
            .map(|(&w, _)| w)
            .collect();
        if can.is_empty() {
            return None;
        }
        let best = self.waiting.best(can);
        let (round, _) = self.waiting.open.remove(&best).expect("open");
        self.waiting.named = Some(best);
        let reply = HoldReply::PreVote {
            round,
            refusal: None,
            highest: self.durable.highest,
        };
        Some((best, reply))
    }
}
