//! A voter that keeps an epoch for a member whose release finds no way to
//! it: that member says so to those that claim its hold, and a candidate
//! that waits for that voter makes way, until it hears from the voter
//! again. A candidate does the same for the voters that name a member
//! that membership has out of its reach.

use super::*;

impl HoldCandidate {
    /// The voters this candidate counts out of reach as keeping an epoch
    /// for a member that cannot release it there, by that member: its
    /// release found no way to them, or membership has it out of this
    /// candidate's reach, so that no claim tells it to make way.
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
    /// as holder at that epoch or an older one, and so may wait on them,
    /// hears that `voter` keeps `token` for this one still
    /// ([`PeerMessage::Unreleased`]).
    pub(super) fn tell_unreleased(&self, token: Stamp, voter: WorkerId) -> Vec<Output> {
        (self.claimers.iter())
            .filter(|&&m| m != self.id)
            .map(|&m| Output::Peer(m, PeerMessage::Unreleased { token, voter }))
            .collect()
    }

    /// The request of the release `round`, which a quorum took, found no
    /// way to `voter`: the voter keeps that epoch for this member, and
    /// gives nobody else the hold until the release reaches it. The
    /// members that claimed its hold hear so once, as while the release
    /// goes on, and the request goes again once the voter is back
    /// ([`Self::voter_back`]), as every request lost with its link does.
    pub(super) fn ended_release_unreachable(
        &mut self,
        voter: WorkerId,
        round: RoundId,
    ) -> Vec<Output> {
        match self.last_release {
            Some((r, token)) if r == round && self.config.voters.binary_search(&voter).is_ok() => {
                match self.lost_releases.insert(voter) {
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
                vec![Output::Request(voter, self.release_request(round, token))]
            }
            _ => Vec::new(),
        }
    }

    /// The request of the last release, `token` in `round`, to send again:
    /// it says what the member wants now, not when first sent.
    pub(super) fn release_request(&self, round: RoundId, token: Stamp) -> HoldRequest {
        let waits = self.waits(None);
        #[cfg(test)]
        let waits = waits || self.stale_waits;
        HoldRequest::Release {
            round,
            token,
            successor: None,
            version: self.version,
            waits,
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
    /// it a frame that does not name `from` as holder, or names it at an
    /// epoch newer than `token`, or a link to it opens
    /// ([`Self::heard_from`], [`Self::voter_back`]); an attempt that
    /// stalled then asks anew.
    pub(super) fn take_unreleased(
        &mut self,
        from: WorkerId,
        token: Stamp,
        voter: WorkerId,
    ) -> Vec<Output> {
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
        self.unreleased_at.insert(voter, token);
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

    /// Takes in the members that membership has in its view and out of
    /// this candidate's reach, as it changes: an event of membership, never
    /// a link that closed. No claim tells such a member to make way, so the
    /// attempt under way counts each voter that names it as holder, and
    /// has not said yes, out of reach, as on that member's word that its
    /// release found no way there ([`PeerMessage::Unreleased`]). A member
    /// that membership has in reach again counts as a link to it that
    /// opened ([`Self::voter_back`]): the voters counted out for it count
    /// in again. A member that membership says is dead is apart from
    /// nobody: each voter frees the epoch it keeps for it once its own
    /// membership says so, and answers the pre-vote that waits there.
    ///
    /// [`PeerMessage::Unreleased`]: super::PeerMessage::Unreleased
    pub fn members_apart(&mut self, apart: BTreeSet<WorkerId>) -> Vec<Output> {
        if apart == self.apart {
            return Vec::new();
        }
        let back: BTreeSet<WorkerId> = self.apart.difference(&apart).copied().collect();
        self.apart = apart;
        let marked = self.unreleased.len();
        self.unreleased.retain(|_, m| !back.contains(m));
        let unreleased = &self.unreleased;
        self.unreleased_at.retain(|v, _| unreleased.contains_key(v));
        let mut out = if self.unreleased.len() < marked {
            self.counted_in_again()
        } else {
            Vec::new()
        };
        self.mark_apart();
        out.extend(self.make_way_for_unreleased());
        out
    }

    /// Counts out of reach each voter of the attempt under way whose last
    /// answer named a member apart from this candidate as holder, and that
    /// has not said yes.
    pub(super) fn mark_apart(&mut self) {
        let Some(round) = self.attempt_round() else {
            return;
        };
        let voters: Vec<(WorkerId, WorkerId)> = (round.word.iter())
            .filter(|&(v, h)| self.apart.contains(h) && !round.yes.contains(v))
            .map(|(&v, &h)| (v, h))
            .collect();
        for &(v, _) in &voters {
            self.unreleased_at.remove(&v);
        }
        self.unreleased.extend(voters);
    }

    /// Takes in `reply` of `voter` as its last word in the attempt under
    /// way: one that names a member apart from this candidate as holder
    /// counts the voter out of reach, unless it said yes.
    pub(super) fn take_word(&mut self, voter: WorkerId, reply: &HoldReply) {
        let round = match &mut self.state {
            State::PreVote { round } | State::Grant { round, .. } => round,
            _ => return,
        };
        if reply.round() != round.id {
            return;
        }
        let holder = match *reply {
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder }),
                ..
            }
            | HoldReply::Refused {
                refusal: Refusal::Held { holder },
                ..
            } => holder,
            _ => {
                round.word.remove(&voter);
                return;
            }
        };
        round.word.insert(voter, holder);
        if self.apart.contains(&holder) && !round.yes.contains(&voter) {
            self.unreleased.insert(voter, holder);
            self.unreleased_at.remove(&voter);
        }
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
        // Nor is it withdrawn where the grant round under way made way.
        let floor = self.last_token(self.highest);
        self.stays.extend(out.iter().map(|&v| (v, floor)));
        let at = self.ways_made();
        let mut made_way = self.fail_attempt(true);
        made_way
            .retain(|o| !matches!(o, Output::Withdraw(v, _) if out.contains(v) || at.contains(v)));
        self.open.extend(out);
        self.open.extend(at);
        made_way
    }

    /// A frame came from `voter`: unless it names the member whose release
    /// found no way to it as holder, the voter counts in reach again. So
    /// it does if it names that member at an epoch newer than the one the
    /// member's word said it keeps, as the voter keeps that epoch no more,
    /// and the word was of it alone.
    pub(super) fn heard_from(&mut self, voter: WorkerId, reply: &HoldReply) {
        let Some(&member) = self.unreleased.get(&voter) else {
            return;
        };
        let kept = self.unreleased_at.get(&voter).copied();
        let names = match *reply {
            HoldReply::PreVote {
                refusal: Some(Refusal::Held { holder }),
                highest,
                ..
            }
            | HoldReply::Refused {
                refusal: Refusal::Held { holder },
                highest,
                ..
            } => holder == member && kept.is_none_or(|t| highest <= t),
            _ => false,
        };
        if !names {
            self.unreleased.remove(&voter);
            self.unreleased_at.remove(&voter);
        }
    }
}
