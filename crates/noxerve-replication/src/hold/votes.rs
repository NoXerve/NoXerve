//! Which votes count in a round, and which voters can still vote in it: an
//! attempt and a handover end once they are too few (protocol.md, section
//! 7.5).

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::{Certificate, HoldCandidate, Output, RoundId, State, VoterKey};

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
    /// way, which goes on from the votes left. A holder asks the others, and
    /// stops if they are no quorum. Certificates are checked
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
        // A holder needs a quorum of voters that did not lie: it asks them.
        let mut out = match self.state {
            State::Holding { confirm: None, .. } => self.start_confirm(),
            _ => Vec::new(),
        };
        let Some(round) = self.round_mut() else {
            return out;
        };
        round.yes.remove(&liar);
        round.votes.retain(|v| v.seal.key != key);
        out.extend(self.tally(false));
        out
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
            .verify_by_worker(&c.instance, &c.voters, c.faults, c.scheme)
            .is_ok()
    }

    /// Whether a vote in `certificate` is of a voter that lied.
    pub(super) fn has_vote_of_a_liar(&self, certificate: &Certificate) -> bool {
        let mut votes = certificate.votes.iter();
        votes.any(|v| self.evicted.contains(&v.key))
    }

    /// Takes in that `voter` gave no vote in the round under way, as it
    /// votes in another voter set: the round goes on without it.
    pub fn abstains(&mut self, voter: WorkerId) -> Vec<Output> {
        match self.round_mut().map(|r| r.id) {
            Some(round) => self.unreachable(voter, round),
            None => Vec::new(),
        }
    }

    /// Takes in that the request of `round` did not reach `voter`: no way
    /// to it opened. An attempt or a handover ends once too few voters have
    /// voted or still can, and a hold is unconfirmed or ends. Another round
    /// is not concerned, and neither is a plain release, which goes on until
    /// a quorum took it, except the last release, once a quorum took it:
    /// it goes to the voter again once the voter is back.
    pub fn unreachable(&mut self, voter: WorkerId, round: RoundId) -> Vec<Output> {
        let current = match &mut self.state {
            State::PreVote { round }
            | State::Grant { round, .. }
            | State::Releasing {
                round,
                successor: Some(_),
                ..
            }
            | State::Holding {
                confirm: Some(round),
                ..
            } => round,
            State::Releasing { round: r, .. } if r.id == round => {
                return self.release_unreachable(voter, round);
            }
            _ => return self.ended_release_unreachable(voter, round),
        };
        if current.id != round || !self.config.voters.contains(&voter) {
            // A release that ended, whatever the member does now.
            return self.ended_release_unreachable(voter, round);
        }
        // An answer came, so a way did: the request that found none went
        // before it.
        if current.answered(voter) || current.waits.contains(&voter) {
            return Vec::new();
        }
        if current.backed.remove(&voter) {
            return self.ask([voter]);
        }
        current.lost.insert(voter);
        self.tally(false)
    }

    /// The request of a release round found no way to `voter`: it is asked
    /// again once the voter is back. A release has no deadline.
    fn release_unreachable(&mut self, voter: WorkerId, round: RoundId) -> Vec<Output> {
        if let State::Releasing {
            round: current,
            token,
            successor,
        } = &mut self.state
            && current.id == round
            && self.config.voters.contains(&voter)
        {
            if current.backed.remove(&voter) {
                return self.ask([voter]);
            }
            current.lost.insert(voter);
            // A release, not a handover: the voter keeps the epoch for this
            // member, and those that claim its hold hear so.
            if successor.is_none() {
                let token = *token;
                return self.tell_unreleased(token, voter);
            }
        }
        Vec::new()
    }
}
