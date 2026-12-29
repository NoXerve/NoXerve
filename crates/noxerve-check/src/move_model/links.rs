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
//! One that recovers and whose recovery waits only for voters it cannot
//! reach, down or cut off from it, cannot come to vote: it refuses with
//! `recovering`, also what it kept, on the events that may bring that
//! about (a crash, a cut, an answer to its recovery). A release it keeps
//! all the same, refused once, and decides once it can vote
//! (`answered_once_recovered`).
//! A candidate's withdrawal goes over the net as any message.
//!
//! Two workers may be cut off from each other until the cut heals. A link
//! between them closes once, as the runtime's does when it loses what it
//! sends: a request sent over the cut then finds no way, as one to a voter
//! that is down, and anything else sent over it is lost, without a fault.
//! A voter takes in no set named by one cut off from it. As the cut heals,
//! the link opens again.

use noxerve_replication::hold::{answered_once_recovered, recovering, takes_the_place};

use super::*;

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
        if matches!(w.voters[v], Voter::Down(..)) || Self::is_cut(w, from, to) {
            let out = w.candidates[c].candidate.unreachable(to, request.round());
            self.outputs(w, c, out);
            return true;
        }
        if !self.cannot_vote(w, v) {
            return false;
        }
        if self.unable(w, v) {
            let (life, recorded) = Self::names(w, v);
            let reply = recovering(request);
            let signed =
                SignedReply::sign(reply, from, &Instance::default(), 0, life, &ModelKey(to));
            w.net.insert(Envelope {
                from: to,
                to: from,
                msg: Msg::Reply(signed, life, recorded),
            });
            if answered_once_recovered(request) && self.mutant != Mutant::ForgetsRefused {
                Self::keep(w, (from, to), set, request, true);
            }
            return true;
        }
        Self::keep(w, (from, to), set, request, false);
        true
    }

    /// Voter `to` keeps `request` of candidate `from`, on `set`, where it
    /// takes the place of the one kept ([`takes_the_place`]).
    fn keep(
        w: &mut World,
        (from, to): (WorkerId, WorkerId),
        set: &[WorkerId],
        request: &HoldRequest,
        refused: bool,
    ) {
        let newer =
            |(_, kept, _): &(Vec<WorkerId>, HoldRequest, bool)| takes_the_place(kept, request);
        if w.kept.get(&(to, from)).is_none_or(newer) {
            w.kept
                .insert((to, from), (set.to_vec(), request.clone(), refused));
        }
    }

    /// Whether voter `v` recovers and its recovery waits only for voters
    /// it cannot reach: down, or cut off from it.
    fn unable(&self, w: &World, v: usize) -> bool {
        let Voter::Recovering(r) = &w.voters[v] else {
            return false;
        };
        let me = self.voters[v];
        let reaches = |x: WorkerId| {
            !Self::is_cut(w, me, x)
                && self
                    .voter_index(x)
                    .is_some_and(|i| !matches!(w.voters[i], Voter::Down(..)))
        };
        !r.may_end(reaches)
    }

    /// Each voter that cannot come to vote now ([`MoveModel::unable`])
    /// refuses the requests it kept, as `recovering`, but a release it
    /// refused so already, which waits on.
    pub(super) fn refuse_kept(&self, w: &mut World) {
        for v in 0..w.voters.len() {
            if !self.unable(w, v) {
                continue;
            }
            let voter = self.voters[v];
            let mine: Vec<_> = (w.kept.iter())
                .filter(|((to, _), (_, _, refused))| *to == voter && !refused)
                .map(|((_, from), kept)| (*from, kept.clone()))
                .collect();
            w.kept
                .retain(|&(to, _), (_, _, refused)| to != voter || *refused);
            for (from, (set, request, _)) in mine {
                self.request(w, from, voter, set, request);
            }
        }
    }

    /// Voter `v` may be able to vote now: it decides each request it kept,
    /// as if it came now.
    pub(super) fn answer_kept(&self, w: &mut World, v: usize) {
        self.answer_asks(w, v);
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
        for (from, (set, request, _)) in mine {
            self.request(w, from, voter, set, request);
        }
    }

    /// Candidate `from`'s withdrawal of `round` reaches voter `to`: a
    /// request of it that the voter kept is not decided later, and the
    /// voter takes it as the runtime's does: a pre-vote of it that waits
    /// there goes, and so does a naming that a release with `waits` kept,
    /// after which a waiter there may be answered at once. A withdrawal
    /// lost on the way closes the link, which ends that naming too.
    pub(super) fn withdrawn(&self, w: &mut World, to: WorkerId, from: WorkerId, round: RoundId) {
        if w.kept
            .get(&(to, from))
            .is_some_and(|(_, k, _)| k.round() <= round)
        {
            w.kept.remove(&(to, from));
        }
        let Some(v) = self.voter_index(to) else {
            return;
        };
        if let Voter::Up(up, _) | Voter::Awaiting { voter: up, .. } = &mut w.voters[v] {
            up.withdraw(from, round);
            Self::due(w, v, to);
        }
    }

    /// Whether `a` and `b` are cut off from each other.
    pub(super) fn is_cut(w: &World, a: WorkerId, b: WorkerId) -> bool {
        w.cut.contains(&(a.min(b), a.max(b)))
    }

    /// Cuts `a` and `b` off from each other: what is in flight
    /// between them is lost, and a link between them closes.
    pub fn cut(&self, w: &mut World, a: WorkerId, b: WorkerId) {
        let pair = (a.min(b), a.max(b));
        w.cut.insert(pair);
        w.net
            .0
            .retain(|(_, e, _)| (e.from.min(e.to), e.from.max(e.to)) != pair);
        self.closed(w, a, b);
        self.asks_closed(w, a, b);
        self.refuse_kept(w);
    }

    /// Ends the cut between `a` and `b`: a link between a candidate and a
    /// voter opens again, and the candidate takes the voter as back.
    pub fn heal(&self, w: &mut World, a: WorkerId, b: WorkerId) {
        w.cut.remove(&(a.min(b), a.max(b)));
        let (candidate, voter) = match self.candidate_index(a) {
            Some(_) => (a, b),
            None => (b, a),
        };
        if let (Some(c), Some(_)) = (self.candidate_index(candidate), self.voter_index(voter)) {
            let out = w.candidates[c].candidate.voter_back(voter);
            self.outputs(w, c, out);
        }
        self.asks_back(w, a, b);
    }

    /// `e` was lost: if it went between a candidate and a voter, their link
    /// closed.
    pub(super) fn lost(&self, w: &mut World, e: &Envelope) {
        self.closed(w, e.from, e.to);
        self.asks_closed(w, e.from, e.to);
        self.movers_hear(w, |at| at == e.from, e.to);
        self.movers_hear(w, |at| at == e.to, e.from);
    }

    /// The movers at the workers that `at` picks hear that `worker` may
    /// answer no more, as their links to it closed, and each tells its
    /// mover so.
    fn movers_hear(&self, w: &mut World, at: impl Fn(WorkerId) -> bool, worker: WorkerId) {
        for i in 0..self.movers.len() {
            if let Some(mover) = w.movers[i].mover.as_mut().filter(|_| at(self.movers[i].0)) {
                mover.lost(worker);
                self.mover_outputs(w, i, Vec::new());
            }
        }
        for c in 0..self.candidates.len() {
            let own = w.candidates[c].own.mover.as_mut();
            if let Some(mover) = own.filter(|_| at(self.candidates[c])) {
                mover.lost(worker);
                self.own_outputs(w, c, Vec::new());
            }
        }
    }

    /// The link between `a` and `b` closed, if one is a candidate and the
    /// other a voter.
    fn closed(&self, w: &mut World, a: WorkerId, b: WorkerId) {
        let (candidate, voter) = match self.candidate_index(a) {
            Some(_) => (a, b),
            None => (b, a),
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
        self.movers_hear(w, |_| true, id);
        self.asks_of_voter(w, v, true);
        self.refuse_kept(w);
    }

    /// Voter `v` is up again: the candidates' links to it open again.
    pub(super) fn came_back(&self, w: &mut World, v: usize) {
        for c in 0..w.candidates.len() {
            let out = w.candidates[c].candidate.voter_back(self.voters[v]);
            self.outputs(w, c, out);
        }
        self.asks_of_voter(w, v, false);
    }

    /// Candidate `c` starts again: the voters' links to it close, and what
    /// they kept of it is not decided later.
    pub(super) fn candidate_gone(&self, w: &mut World, c: usize) {
        let id = self.candidates[c];
        w.kept.retain(|&(_, from), _| from != id);
        Self::asks_of_candidate_gone(w, id);
        for v in 0..w.voters.len() {
            if let Voter::Up(up, _) | Voter::Awaiting { voter: up, .. } = &mut w.voters[v] {
                up.link_closed(id, 0);
                Self::due(w, v, self.voters[v]);
            }
        }
    }
}
