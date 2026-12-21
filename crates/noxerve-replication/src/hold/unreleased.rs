//! A voter that keeps an epoch for a member whose release finds no way to
//! it: that member says so to those that claim its hold, and a candidate
//! that waits for that voter makes way, until it hears from the voter
//! again. A candidate whose claim finds no way to the member that voters
//! name does the same.

use super::*;

impl HoldCandidate {
    /// The voters this candidate counts out of reach as keeping an epoch
    /// for a member that cannot release it there, by that member: its
    /// release found no way to them, or this candidate's claim found no
    /// way to it.
    pub fn unreleased(&self) -> &BTreeMap<WorkerId, WorkerId> {
        &self.unreleased
    }

    /// The round of the attempt under way.
    fn attempt_round(&self) -> Option<&Round> {
        match &self.state {
            State::PreVote { round } | State::Grant { round, .. } => Some(round),
            _ => None,
        }
    }

    /// The release round of `token` found no way to `voter`: each member
    /// that told this one, by a `back` with `claims`, that voters name it
    /// as holder, and so may wait on them, hears that `voter` keeps `token`
    /// for this one still ([`PeerMessage::Unreleased`]).
    pub(super) fn tell_unreleased(&self, token: Stamp, voter: WorkerId) -> Vec<Output> {
        (self.told.iter())
            .filter(|&&m| m != self.id)
            .map(|&m| Output::Peer(m, PeerMessage::Unreleased { token, voter }))
            .collect()
    }

    /// The request of the release `round`, which a quorum took, found no
    /// way to `voter`: the voter keeps that epoch for this member, and
    /// gives nobody else the hold until the release reaches it. The
    /// members that claimed its hold hear so once, as while the release
    /// goes on, unless membership says the voter is out of this member's
    /// reach: dead or cut off from the group, it is out of theirs too, and
    /// a group of hundreds is not told of a crashed voter by each member
    /// whose release it missed. The request goes again once the voter is
    /// back ([`Self::voter_back`]), as every request lost with its link
    /// does.
    pub(super) fn ended_release_unreachable(
        &mut self,
        voter: WorkerId,
        round: RoundId,
    ) -> Vec<Output> {
        match self.last_release {
            Some((r, token)) if r == round && self.config.voters.binary_search(&voter).is_ok() => {
                match self.lost_releases.insert(voter) && !self.gone.contains(&voter) {
                    true => self.tell_unreleased(token, voter),
                    false => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// The last release again to `voter`, if its request found no way
    /// there after a quorum took it: the voter is back.
    pub(super) fn release_again(&mut self, voter: WorkerId) -> Vec<Output> {
        match self.last_release {
            Some((round, token)) if self.lost_releases.remove(&voter) => {
                let request = HoldRequest::Release {
                    round,
                    token,
                    successor: None,
                    version: self.version,
                };
                vec![Output::Request(voter, request)]
            }
            _ => Vec::new(),
        }
    }

    /// Member `from` says that its release of `token` found no way to
    /// `voter`, which keeps that epoch for it. If the attempt under way met
    /// voters that named `from` as holder, and `voter` has not said yes, it
    /// counts `voter` out of reach, as the voter gives the hold to nobody
    /// else until `from` finds a way to it: with too few voters left to
    /// win, the attempt ends and withdraws its pre-votes, so that the
    /// voters it waited at can name another member, and it asks again at
    /// membership's heartbeat or when a voter is back ([`Self::is_stalled`]).
    /// The voter counts out of reach only until this candidate hears from
    /// it a frame that does not name `from` as holder, or a link to it
    /// opens ([`Self::heard_from`], [`Self::voter_back`]); an attempt that
    /// stalled then asks anew.
    pub(super) fn take_unreleased(&mut self, from: WorkerId, voter: WorkerId) -> Vec<Output> {
        if from == self.id || self.config.voters.binary_search(&voter).is_err() {
            return Vec::new();
        }
        let Some(round) = self.attempt_round() else {
            return Vec::new();
        };
        if !round.held_by.contains_key(&from) || round.yes.contains(&voter) {
            return Vec::new();
        }
        self.unreleased.insert(voter, from);
        self.make_way_for_unreleased()
    }

    /// A voter counted out counts in reach again: a candidate whose last
    /// attempt stalled asks anew, now if it is idle, and once its release
    /// under way ends otherwise.
    pub(super) fn counted_in_again(&mut self) -> Vec<Output> {
        if !self.stalled {
            return Vec::new();
        }
        if !self.is_idle() {
            self.stalled = false;
            return Vec::new();
        }
        self.unstall()
    }

    /// No way took a claim to `member`: the attempt under way counts each
    /// voter that named `member` as holder, and has not said yes, out of
    /// reach, as on `member`'s word that its release found no way there.
    pub(super) fn holder_unreached(&mut self, member: WorkerId) -> Vec<Output> {
        let Some(round) = self.attempt_round() else {
            return Vec::new();
        };
        let voters: Vec<WorkerId> = (round.naming.iter())
            .filter(|&(v, &h)| h == member && !round.yes.contains(v))
            .map(|(&v, _)| v)
            .collect();
        for voter in voters {
            self.unreleased.insert(voter, member);
        }
        self.make_way_for_unreleased()
    }

    /// Ends the attempt under way, as stalled, if the voters that may grant
    /// it are fewer than a quorum once those that keep an epoch for a
    /// member that cannot release it count out.
    pub(super) fn make_way_for_unreleased(&mut self) -> Vec<Output> {
        let Some(round) = self.attempt_round() else {
            return Vec::new();
        };
        let out: BTreeSet<WorkerId> = (self.unreleased.keys())
            .filter(|v| {
                !round.yes.contains(*v) && !round.lost.contains(*v) && !self.gone.contains(*v)
            })
            .copied()
            .collect();
        if out.is_empty() || self.reach().saturating_sub(out.len()) >= self.config.quorum() {
            return Vec::new();
        }
        // The pre-votes stay at the voters counted out, where they wait or
        // are on their way: once such a voter can grant, as when membership
        // tells it the member it keeps the epoch for is dead, it answers,
        // and this candidate, hearing it, asks anew.
        let mut made_way = self.fail_attempt(true);
        made_way.retain(|o| !matches!(o, Output::Withdraw(v, _) if out.contains(v)));
        self.open.extend(out);
        made_way
    }

    /// A frame came from `voter`: unless it names the member whose release
    /// found no way to it as holder, the voter counts in reach again.
    pub(super) fn heard_from(&mut self, voter: WorkerId, reply: &HoldReply) {
        let Some(&member) = self.unreleased.get(&voter) else {
            return;
        };
        let names = match reply {
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder }),
                ..
            }
            | HoldReply::Refused {
                refusal: Refusal::Held { holder },
                ..
            } => *holder == member,
            _ => false,
        };
        if !names {
            self.unreleased.remove(&voter);
        }
    }
}
