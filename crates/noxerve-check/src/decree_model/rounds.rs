//! Rounds: phase 1 as VFindSafe from the round's ballot down, as in
//! Vertical Paxos I, and phase 2 on the resolver's first set (rule 8).

use super::*;

impl DecreeModel {
    /// Whether member `m` may start a round now: it needs the decision at
    /// its epoch, knows the change to that epoch complete, and is in the
    /// first set there.
    pub(super) fn may_resolve(&self, w: &World, m: u8) -> bool {
        self.wants_round(w, m)
            && !w.open.iter().any(|r| r.by == m)
            && w.open.len() < self.resolvers
            && w.rounds < self.rounds
    }

    /// Whether member `m` needs a round by rule 8: it has no decision,
    /// holds a first use, and knows the change to its epoch complete.
    fn wants_round(&self, w: &World, m: u8) -> bool {
        let n = &w.members[m as usize];
        let k = n.epoch;
        n.acts()
            && n.decision.is_none()
            && (!n.held.is_empty() || self.eager)
            && n.heard >= k
            && self.place(k as usize) & bit(m) != 0
    }

    /// Whether the search's budget of rounds is spent while a member that
    /// holds a first use, with no round open, needs one: liveness past
    /// that point is not searched.
    pub(super) fn out_of_rounds(&self, w: &World) -> bool {
        w.rounds >= self.rounds
            && members(self.all()).any(|m| {
                self.wants_round(w, m)
                    && !w.members[m as usize].held.is_empty()
                    && !w.open.iter().any(|r| r.by == m)
            })
    }

    /// Member `m` starts a round at its epoch, reading its own first set
    /// first.
    pub(super) fn start_round(w: &mut World, m: u8, place: Set) {
        let k = w.members[m as usize].epoch;
        let ballot = Ballot::round(k, w.bids, m);
        w.bids += 1;
        w.rounds += 1;
        w.open.push(Round {
            by: m,
            ballot,
            reading: k,
            answered: 0,
            best: None,
            value: None,
            settled: 0,
        });
        for to in members(place) {
            Self::send(w, m, to, Msg::Resolve(k, ballot));
        }
    }

    /// Member `m` handles phase 1 for epoch `j` of round `b` from `r`;
    /// `r` hears the answer if `heard`. It takes the decree of `j` first,
    /// and with it any transfer vote rule 7 gives it.
    pub(super) fn resolve(&self, w: &mut World, r: u8, m: u8, j: u8, b: Ballot, heard: bool) {
        if w.members[m as usize].lost && self.mutant != DecreeMutant::LostStateAnswers {
            return;
        }
        if self.mutant != DecreeMutant::AnswersBeforeDecree {
            self.hear_to(w, m, j);
        }
        let n = &mut w.members[m as usize];
        let reply = match n.decision {
            Some(d) if self.mutant != DecreeMutant::DecisionUnsaid => Reply {
                decision: Some(d),
                ..Reply::default()
            },
            _ if n.promise.is_some_and(|p| p > b) => {
                if heard {
                    Self::end_round(w, r, b);
                }
                return;
            }
            _ => {
                n.promise = Some(b);
                let mut reply = Reply::default();
                reply.votes[j as usize] = n.votes[j as usize];
                reply
            }
        };
        if heard {
            self.resolved(w, r, m, j, b, reply);
        }
    }

    /// The resolver takes an answer to phase 1. With a read quorum of the
    /// first set it reads, it stops at the vote in the highest ballot, or
    /// with every value safe below a settled first ballot, or reads the
    /// first set before.
    fn resolved(&self, w: &mut World, r: u8, from: u8, j: u8, b: Ballot, reply: Reply) {
        let settled = w.members[r as usize].settled;
        let Some(round) = w.open.iter_mut().find(|x| x.by == r && x.ballot == b) else {
            return;
        };
        if round.value.is_some() || round.reading != j {
            return;
        }
        let s = self.place(j as usize);
        let mut value = reply.decision;
        round.answered |= bit(from);
        round.best = round.best.max(reply.votes[j as usize]);
        if value.is_none() && round.answered.count_ones() >= read_quorum(s) {
            let stops = settled & bit(j) != 0 || self.mutant == DecreeMutant::StopsAtUnsettled;
            if let Some((_, v)) = round.best {
                value = Some(v);
            } else if stops || j == 0 {
                value = Some(self.place(b.epoch as usize));
            } else {
                round.reading = j - 1;
                round.answered = 0;
                round.best = None;
                for to in members(self.place(j as usize - 1)) {
                    Self::send(w, r, to, Msg::Resolve(j - 1, b));
                }
                return;
            }
        }
        if let Some(v) = value {
            round.value = Some(v);
            for to in members(self.place(b.epoch as usize)) {
                Self::send(w, r, to, Msg::Settle(b, v));
            }
        }
    }

    /// Member `m` handles phase 2 of round `b` from `r`, with value `v`;
    /// `r` hears the answer if `heard`.
    pub(super) fn settle(&self, w: &mut World, r: u8, m: u8, b: Ballot, v: Set, heard: bool) {
        if w.members[m as usize].lost && self.mutant != DecreeMutant::LostStateAnswers {
            return;
        }
        if self.mutant != DecreeMutant::AnswersBeforeDecree {
            self.hear_to(w, m, b.epoch);
        }
        let n = &w.members[m as usize];
        match n.decision {
            Some(d) if d != v => {
                if heard {
                    Self::end_round(w, r, b);
                    Self::know(w, r, d);
                    self.settle_held(w, r);
                }
                return;
            }
            Some(_) => {}
            None if n.promise.is_some_and(|p| p > b) => {
                if heard {
                    Self::end_round(w, r, b);
                }
                return;
            }
            None => self.cast(w, m, b, v),
        }
        if heard {
            self.settled(w, r, m, b);
        }
    }

    /// The resolver takes a `settled`; with a write quorum it decides,
    /// stores the decision and tells it to its first set.
    fn settled(&self, w: &mut World, r: u8, from: u8, b: Ballot) {
        let s = self.place(b.epoch as usize);
        let Some(round) = w.open.iter_mut().find(|x| x.by == r && x.ballot == b) else {
            return;
        };
        round.settled |= bit(from);
        if round.settled.count_ones() < write_quorum(s) {
            return;
        }
        let v = round.value.expect("phase 2 has its value");
        Self::end_round(w, r, b);
        Self::know(w, r, v);
        for to in members(s & !bit(r)) {
            Self::send(w, r, to, Msg::Know(v));
        }
        self.settle_held(w, r);
    }

    /// The round `b` of `r` ends: refused or decided.
    fn end_round(w: &mut World, r: u8, b: Ballot) {
        w.open.retain(|x| !(x.by == r && x.ballot == b));
    }

    /// The rounds of resolver `m` end with its lifetime, and leave the
    /// budget.
    pub(super) fn end_rounds(w: &mut World, m: u8) {
        let ended = w.open.iter().filter(|r| r.by == m).count() as u8;
        w.rounds -= ended;
        w.open.retain(|r| r.by != m);
    }
}
