//! Workers that know by name alone a set that a move made: voters that
//! catch up, and candidates that start again.

use super::*;

impl MoveModel {
    /// The newest set that a voter which is up names, with the set it grew
    /// from: what a worker learns as it catches up. The voter names a set
    /// it awaits as well. A voter named `but` hears only those it can
    /// reach, as the runtime's takes in only sets named by workers it heard.
    pub(super) fn named(&self, w: &World, but: Option<usize>) -> (Vec<WorkerId>, Vec<WorkerId>) {
        let heard = |v: usize| but.is_none_or(|b| !Self::is_cut(w, self.voters[b], self.voters[v]));
        let others = (w.voters.iter().enumerate()).filter(|(v, _)| Some(*v) != but && heard(*v));
        let named = others.filter_map(|(_, voter)| match voter {
            Voter::Up(v, set) => {
                let last = v.moving().moves.last().filter(|m| m.to == *set);
                let from = last.map(|m| m.from.clone()).unwrap_or_default();
                Some((set.clone(), from))
            }
            Voter::Awaiting { set, from, .. } => Some((set.clone(), from.clone())),
            Voter::Down(..) | Voter::Recovering(_) => None,
        });
        let first = (self.from.clone(), Vec::new());
        named
            .chain([first])
            .max_by_key(|(s, _)| s.len())
            .expect("one")
    }

    /// Voter `v`, pinned to nothing, catches up.
    pub(super) fn catch_up(&self, w: &mut World, v: usize) {
        w.newcomers.remove(&self.voters[v]);
        let (set, from) = self.named(w, Some(v));
        let Voter::Up(voter, pinned) = &w.voters[v] else {
            return;
        };
        if !pinned.is_empty() {
            return;
        }
        let voter = voter.clone();
        w.voters[v] = match from.is_empty() || self.mutant == Mutant::NamedAsFirst {
            true => Voter::Up(voter, set),
            false => Voter::Awaiting { voter, set, from },
        };
        self.answer_kept(w, v);
    }

    /// Candidate `c` starts again, in a new incarnation. Its worker keeps
    /// the moves it learned.
    pub(super) fn again(&self, w: &mut World, c: usize) {
        let before = &w.candidates[c].candidate;
        let life = before.lifetime().incarnation + 1;
        let kept = before.moves().to_vec();
        let (set, from) = self.named(w, None);
        let rank = u32::try_from(c).expect("few candidates");
        let new = |config| HoldCandidate::new(self.candidates[c], life, config, rank);
        let node = &mut w.candidates[c];
        // Its worker starts again: it knows of no install it made.
        node.installs.clear();
        node.own = Default::default();
        self.candidate_gone(w, c);
        let node = &mut w.candidates[c];
        (node.candidate, node.awaits) = match (kept.is_empty(), from.is_empty()) {
            _ if self.mutant == Mutant::ForgottenMoves => (new(Self::config_on(&set)), None),
            (false, _) => {
                let mut candidate = new(self.config());
                candidate.moved(kept);
                (candidate, None)
            }
            (true, true) => (new(self.config()), None),
            (true, false) => (new(self.config()), Some((set, from))),
        };
    }

    /// One round of those that await moves: each asks the voters of the set,
    /// and of the one before it.
    pub(super) fn ask_for_moves(&self, w: &mut World) {
        let mut asks: Vec<(WorkerId, BTreeSet<WorkerId>)> = Vec::new();
        for (voter, &id) in w.voters.iter().zip(&self.voters) {
            if let Voter::Awaiting { set, from, .. } = voter {
                asks.push((id, set.iter().chain(from).copied().collect()));
            }
        }
        for (node, &id) in w.candidates.iter().zip(&self.candidates) {
            if let Some((set, from)) = &node.awaits {
                asks.push((id, set.iter().chain(from).copied().collect()));
            }
        }
        for (from, of) in asks {
            for to in of.into_iter().filter(|to| *to != from) {
                let chain = Vec::new();
                w.net.insert(Envelope {
                    from,
                    to,
                    msg: Msg::Move(MoveRequest::Install { chain }),
                });
            }
        }
    }

    /// Voter `from` told `to`, which awaits them, the moves it has.
    pub(super) fn told(
        &self,
        w: &mut World,
        from: WorkerId,
        to: WorkerId,
        chain: Vec<MoveCertificate>,
    ) {
        if let Some(c) = self.candidate_index(to) {
            let Some((_, before)) = &w.candidates[c].awaits else {
                return;
            };
            // A voter of the set before that has no moves is on it, and it
            // is the first: the candidate goes on from there, and completes
            // the move if nobody else does.
            if chain.is_empty() && before.contains(&from) {
                w.candidates[c].awaits = None;
            } else {
                self.follow(w, c, from, chain);
            }
        } else if let Some(v) = self.voter_index(to)
            && matches!(w.voters[v], Voter::Awaiting { .. })
            && !chain.is_empty()
        {
            self.move_request(w, to, to, &MoveRequest::Install { chain });
        }
    }

    /// Candidate `c` takes the moves that `from` named, or, if it has more
    /// of them, installs that voter.
    pub(super) fn follow(
        &self,
        w: &mut World,
        c: usize,
        from: WorkerId,
        chain: Vec<MoveCertificate>,
    ) {
        let known = w.candidates[c].candidate.moves().to_vec();
        if chain.len() < known.len() && self.voter_index(from).is_some() {
            return self.install_behind(w, c, from, known);
        }
        if !chain.is_empty() && w.candidates[c].awaits.take().is_some() {
            w.heard = true;
        }
        let out = w.candidates[c].candidate.moved(chain);
        self.outputs(w, c, out);
    }
}
