//! Which voters can still vote in a round: an attempt and a handover end
//! once they are too few (protocol.md, section 7.5).

use noxerve_placement::WorkerId;

use super::{HoldCandidate, Output, RoundId, State};

impl HoldCandidate {
    /// How many voters have voted in the round under way or still can: not
    /// those that refused, that the request did not reach, or whose key is
    /// evicted.
    pub(super) fn able(&self) -> usize {
        let (State::PreVote { round }
        | State::Grant { round, .. }
        | State::Releasing { round, .. }) = &self.state
        else {
            return self.config.voters.len();
        };
        let lied: Vec<WorkerId> = (self.evicted.iter())
            .map(|k| self.config.scheme.owner(k))
            .collect();
        let out = |v| round.no.contains(v) || round.lost.contains(v) || lied.contains(v);
        let able = (self.config.voters.iter()).filter(|v| round.yes.contains(v) || !out(v));
        able.count()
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
