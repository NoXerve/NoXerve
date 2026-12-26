//! What the runtime's links tell the hold, and the requests a voter keeps
//! until it can vote, as the runtime's voters do (`noxerve-runtime`,
//! module `hold`, `Unanswered`).
//!
//! A message lost between a candidate and a voter closes their link: both
//! ends hear of it, and the candidate asks again over the next one. A voter
//! that crashes closes its links, and what was in flight on them is lost; a
//! request sent while it is down does not reach it. Once it is up again,
//! every candidate's link to it opens again, and the candidate takes it as
//! back. A voter that cannot vote yet (it recovers, awaits moves, or has
//! not caught up) answers nothing, keeps the newest request of each
//! candidate, and decides it once it can vote, against what it holds then.

use super::*;

impl Net {
    /// The place of `e` in the order the net keeps, which is arbitrary: a
    /// hash, which leaves out a request's `probe` and `waits` while false,
    /// as the hold model's does (`hold_model`, `Net::key`).
    pub(super) fn order(e: &Envelope) -> u64 {
        let mut h = DefaultHasher::new();
        (e.from, e.to).hash(&mut h);
        match &e.msg {
            Msg::Request(set, r) => {
                (std::mem::discriminant(&e.msg), set).hash(&mut h);
                crate::hold_model::Net::request_key(r, &mut h);
            }
            msg => msg.hash(&mut h),
        }
        h.finish()
    }
}

impl MoveModel {
    /// Whether voter `v` cannot vote yet.
    fn cannot_vote(&self, w: &World, v: usize) -> bool {
        match &w.voters[v] {
            Voter::Recovering(_) | Voter::Awaiting { .. } => true,
            Voter::Up(_, set) => set.is_empty() && w.newcomers.contains(&self.voters[v]),
            Voter::Down(..) => false,
        }
    }

    /// Whether a voter that can vote keeps a request it has not decided.
    pub(super) fn kept_past_able(&self, w: &World) -> bool {
        let able = |v: usize| !self.cannot_vote(w, v);
        (w.kept.keys()).any(|(to, _)| self.voter_index(*to).is_some_and(able))
    }

    /// Takes `request` of candidate `from`, on `set`, at voter `to` if it
    /// cannot answer it now: a voter that is down is out of reach, and one
    /// that cannot vote yet keeps it. Returns whether it took it.
    pub(super) fn not_now(
        &self,
        w: &mut World,
        (from, to): (WorkerId, WorkerId),
        set: &[WorkerId],
        request: &HoldRequest,
    ) -> bool {
        let (Some(v), Some(c)) = (self.voter_index(to), self.candidate_index(from)) else {
            return false;
        };
        if matches!(w.voters[v], Voter::Down(..)) {
            let out = w.candidates[c].candidate.unreachable(to, request.round());
            self.outputs(w, c, out);
            return true;
        }
        if !self.cannot_vote(w, v) {
            return false;
        }
        let newer = |(_, kept): &(Vec<WorkerId>, HoldRequest)| kept.round() <= request.round();
        if w.kept.get(&(to, from)).is_none_or(newer) {
            w.kept.insert((to, from), (set.to_vec(), request.clone()));
        }
        true
    }

    /// Voter `v` may be able to vote now: it decides each request it kept,
    /// as if it came now.
    pub(super) fn answer_kept(&self, w: &mut World, v: usize) {
        if self.cannot_vote(w, v) {
            return;
        }
        let voter = self.voters[v];
        let mine: Vec<_> = (w.kept.iter())
            .filter(|((to, _), _)| *to == voter)
            .map(|((_, from), kept)| (*from, kept.clone()))
            .collect();
        w.kept.retain(|&(to, _), _| to != voter);
        if self.mutant == Mutant::DropsKept {
            return;
        }
        for (from, (set, request)) in mine {
            self.request(w, from, voter, set, request);
        }
    }

    /// Candidate `from` withdrew `round` at voter `to`: a request of it
    /// that the voter kept is not decided later.
    pub(super) fn withdrawn(&self, w: &mut World, to: WorkerId, from: WorkerId, round: RoundId) {
        if w.kept
            .get(&(to, from))
            .is_some_and(|(_, k)| k.round() <= round)
        {
            w.kept.remove(&(to, from));
        }
    }

    /// `e` was lost: if it went between a candidate and a voter, their link
    /// closed.
    pub(super) fn lost(&self, w: &mut World, e: &Envelope) {
        let (candidate, voter) = match self.candidate_index(e.from) {
            Some(_) => (e.from, e.to),
            None => (e.to, e.from),
        };
        let (Some(c), Some(v)) = (self.candidate_index(candidate), self.voter_index(voter)) else {
            return;
        };
        w.kept.remove(&(voter, candidate));
        if let Voter::Up(up, _) | Voter::Awaiting { voter: up, .. } = &mut w.voters[v] {
            up.link_closed(candidate, 0);
            Self::due(w, v, voter);
        }
        let out = w.candidates[c].candidate.link_closed(voter);
        self.outputs(w, c, out);
    }

    /// Voter `v` crashed: its links close, and what was in flight on them,
    /// and what it kept, is lost.
    pub(super) fn went_down(&self, w: &mut World, v: usize) {
        let id = self.voters[v];
        w.kept.retain(|&(to, _), _| to != id);
        let on_link = |e: &Envelope| {
            let ends = [e.from, e.to];
            ends.contains(&id) && ends.iter().any(|&x| self.candidate_index(x).is_some())
        };
        w.net.0.retain(|(_, e, _)| !on_link(e));
        for c in 0..w.candidates.len() {
            let out = w.candidates[c].candidate.link_closed(id);
            self.outputs(w, c, out);
        }
    }

    /// Voter `v` is up again: the candidates' links to it open again.
    pub(super) fn came_back(&self, w: &mut World, v: usize) {
        for c in 0..w.candidates.len() {
            let out = w.candidates[c].candidate.voter_back(self.voters[v]);
            self.outputs(w, c, out);
        }
    }

    /// Candidate `c` starts again: the voters' links to it close, and what
    /// they kept of it is not decided later.
    pub(super) fn candidate_gone(&self, w: &mut World, c: usize) {
        let id = self.candidates[c];
        w.kept.retain(|&(_, from), _| from != id);
        for v in 0..w.voters.len() {
            if let Voter::Up(up, _) | Voter::Awaiting { voter: up, .. } = &mut w.voters[v] {
                up.link_closed(id, 0);
                Self::due(w, v, self.voters[v]);
            }
        }
    }
}
