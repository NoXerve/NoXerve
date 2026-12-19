//! Which votes count in a round, and which voters can still vote in it: an
//! attempt and a handover end once they are too few (protocol.md, section
//! 7.5).

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{Certificate, HoldCandidate, Output, RoundId, SignedVote, State, VoterKey};

impl HoldCandidate {
    /// The voters that a proof shows to have lied.
    pub(super) fn liars(&self) -> BTreeSet<WorkerId> {
        let keys = self.evicted.iter();
        keys.map(|k| self.config.scheme.owner(k)).collect()
    }

    /// How many voters have voted in the round under way or still can: not
    /// those that refused, that the request did not reach, or that lied.
    pub(super) fn able(&self) -> usize {
        let (State::PreVote { round }
        | State::Grant { round, .. }
        | State::Releasing { round, .. }
        | State::Holding {
            confirm: Some(round),
            ..
        }) = &self.state
        else {
            return self.config.voters.len();
        };
        let lied = self.liars();
        let out = |v| round.no.contains(v) || round.lost.contains(v) || lied.contains(v);
        let voters = self.config.voters.iter();
        voters.filter(|v| round.yes.contains(v) || !out(v)).count()
    }

    /// Stops counting the votes signed by `key`, whose owner a proof shows
    /// to have lied: those to come, and the one it gave in the round under
    /// way, which goes on from the votes left. Certificates are checked
    /// without its votes.
    pub fn evict(&mut self, key: VoterKey) -> Vec<Output> {
        if !self.evicted.insert(key) {
            return Vec::new();
        }
        if let Some((token, c)) = &self.pending
            && !self.certified(c)
        {
            // Others may have taken the votes left for a grant of it.
            self.stray = self.stray.max(Some(*token));
            self.pending = None;
        }
        let liar = self.config.scheme.owner(&key);
        let Some(round) = self.round_mut() else {
            return Vec::new();
        };
        round.yes.remove(&liar);
        round.votes.retain(|v| v.seal.key != key);
        let votes = round.votes.clone();
        if let State::Holding { renewal, .. } = &mut self.state {
            renewal.retain(|v| v.seal.key != key);
        }
        for vote in votes {
            self.renew(vote);
        }
        self.tally(false)
    }

    /// Whether `certificate` shows that a quorum of this hold's voters,
    /// none of them evicted, granted its epoch to its holder.
    pub fn certified(&self, certificate: &Certificate) -> bool {
        let c = &self.config;
        let honest = Certificate {
            votes: certificate
                .votes
                .iter()
                .filter(|v| !self.evicted.contains(&v.key))
                .copied()
                .collect(),
            ..certificate.clone()
        };
        honest
            .verify_along(&c.instance, &c.voters, &self.moves, c.faults, c.scheme)
            .is_ok()
    }

    /// Takes a vote for the token held toward a certificate that the voters
    /// the hold is on now sign, if the one it has is of a set it moved on
    /// from, since a fence that pinned the new set takes no other, or has a
    /// vote of a voter that lied. The votes may come in any confirm round.
    pub(super) fn renew(&mut self, vote: SignedVote) {
        let quorum = self.config.quorum();
        let honest = match &self.state {
            State::Holding { certificate, .. } => !self.has_vote_of_a_liar(certificate),
            _ => return,
        };
        let (voters, scheme) = (&self.config.voters, self.config.scheme);
        let State::Holding {
            token,
            certificate,
            renewal,
            ..
        } = &mut self.state
        else {
            return;
        };
        let mut signed = certificate.votes.iter().map(|v| scheme.owner(&v.key));
        let here =
            honest && certificate.votes.len() >= quorum && signed.all(|w| voters.contains(&w));
        if here || vote.token != *token || vote.holder != certificate.holder {
            return;
        }
        if renewal.iter().all(|v| v.seal.key != vote.seal.key) {
            renewal.push(vote);
        }
        if renewal.len() >= quorum {
            let votes = std::mem::take(renewal);
            *certificate = Certificate::from_votes(*token, vote.holder, votes);
            certificate.moves.clone_from(&self.moves);
        }
    }

    /// Whether a vote in `certificate` is of a voter that lied.
    pub(super) fn has_vote_of_a_liar(&self, certificate: &Certificate) -> bool {
        let mut votes = certificate.votes.iter();
        votes.any(|v| self.evicted.contains(&v.key))
    }

    /// Takes in that the request of `round` did not reach `voter`: no way
    /// to it opened. An attempt or a handover ends once too few voters have
    /// voted or still can. Another round is not concerned, and neither is a
    /// plain release, which goes on until a quorum took it.
    pub fn unreachable(&mut self, voter: WorkerId, round: RoundId) -> Vec<Output> {
        let current = match &mut self.state {
            State::PreVote { round }
            | State::Grant { round, .. }
            | State::Releasing {
                round,
                successor: Some(_),
                ..
            } => round,
            _ => return Vec::new(),
        };
        if current.id != round || !self.config.voters.contains(&voter) {
            return Vec::new();
        }
        current.lost.insert(voter);
        self.tally(false)
    }
}
