//! A candidate that makes way for a better-ranked member that a voter
//! names.
//!
//! A voter that names a member grants only that one while it names it
//! (voter rule 3): a yes it gave another member before, which that member
//! still counts, is a yes that member lost. Its grant there is refused
//! with [`Refusal::Named`], and once the attempt fails it makes way: the
//! pre-vote waits at that voter, which keeps it, and the member asks
//! again only once that voter says more of it, as when the member named
//! holds, goes, or asks again, or the link to the voter closes, or the
//! voter is out of reach. So a member that a better-ranked one displaces
//! fails once for it, and the better one never fails for it: two
//! candidates cannot take turns at failing each other for ever.

use super::*;

impl HoldCandidate {
    /// The voters that refused this member's grant naming a better-ranked
    /// member, where its pre-vote waits: until one of them says more of
    /// it, it starts no attempt.
    pub fn made_way_at(&self) -> &BTreeSet<WorkerId> {
        &self.made_way_at
    }

    /// Notes a grant of the round under way that `voter` refused naming
    /// a better-ranked member.
    pub(super) fn note_named(&mut self, voter: WorkerId, reply: &HoldReply) {
        if let HoldReply::Refused {
            round,
            refusal: Refusal::Named { .. },
            ..
        } = reply
            && let State::Grant { round: r, token } = &self.state
            && r.id == *round
        {
            // It stored nothing of this grant, nor keeps an older epoch of
            // this member, as it names only while nobody holds there.
            let floor = self.last_token(*token);
            self.made_way_at.insert(voter);
            self.stays.insert(voter, floor);
        }
    }

    /// The grant round under way failed: if a voter refused it naming a
    /// better-ranked member, the candidate makes way. Its pre-vote waits
    /// at each such voter, and it starts no attempt until one of them
    /// says more of it ([`woken`](Self::woken)); otherwise the attempt
    /// fails as one that met another member's grants, and it asks again.
    ///
    /// A voter that refused the grant `named` stored nothing, and keeps no
    /// epoch for this member, as it names only while nobody holds there:
    /// the release of the epoch asked for skips it, as every release of an
    /// epoch no newer does ([`release_past_stays`](Self::release_past_stays)).
    /// Stored there, that release would void a grant of the same epoch to
    /// the member it names, which chose its epoch from what the same voters
    /// said, and the two would go on voiding each other's; and it would end
    /// the pre-vote that waits there for this member's turn.
    ///
    /// A voter that refused it so, and answered its pre-vote again during
    /// the grant round, said more already, and that pre-vote is withdrawn:
    /// the candidate makes way nowhere, and asks again.
    pub(super) fn fail_grant(&mut self) -> Vec<Output> {
        let at = self.ways_made();
        let mut out = self.fail_attempt(false);
        out.retain(|o| !matches!(o, Output::Withdraw(v, _) if at.contains(v)));
        self.open.extend(at);
        out
    }

    /// The voters where the candidate makes way as its grant round under
    /// way ends, however it ends: its pre-vote stays at each, and is not
    /// withdrawn. None if one of them answered that pre-vote again during
    /// the grant round: it said more already ([`fail_grant`](Self::fail_grant)).
    pub(super) fn ways_made(&mut self) -> BTreeSet<WorkerId> {
        let spoke = matches!(&self.state, State::Grant { round, .. }
            if round.spoke.iter().any(|v| self.made_way_at.contains(v)));
        if spoke {
            self.made_way_at.clear();
        }
        self.made_way_at.clone()
    }

    /// Leaves out of the release round under way, which `out` begins, the
    /// voters where a pre-vote of this member is to stay ([`stays`]) and
    /// that keep nothing of it as new as `token`: each counts as one that
    /// released. Taken there, the release would end the pre-vote that
    /// waits there, as a release ends each older attempt of its member, and
    /// the member would wait for a word that never comes. A voter that may
    /// keep `token` takes the release, which ends the pre-vote there: the
    /// member no longer waits for that voter's word, and asks again once
    /// idle if it waits for no other.
    ///
    /// Every release round without a successor goes through here, from
    /// [`start_release`](Self::start_release): a failed grant, an epoch
    /// kept and released later, a `back` or a take-over that an idle
    /// member releases, and one released again once a round ends.
    ///
    /// A release of an epoch handed to this member ([`given`]), or a newer
    /// one, goes past no voter: any of them may take that handover at any
    /// moment, whatever it said before, and would keep the epoch for good
    /// if the release went past it. That holds until the member holds,
    /// also after a release of the epoch went out, as a voter that took
    /// that release before it took the handover keeps the epoch again.
    ///
    /// [`stays`]: Self::stays
    /// [`given`]: Self::given
    pub(super) fn release_past_stays(&mut self, token: Stamp, out: &mut Vec<Output>) {
        let handed = self.given.is_some_and(|g| g <= token);
        if self.stays.is_empty() {
            return;
        }
        let (past, reached): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.stays)
            .into_iter()
            .partition(|&(_, floor)| !handed && token <= floor);
        for v in reached.keys() {
            self.made_way_at.remove(v);
        }
        self.stays = past;
        if self.stays.is_empty() {
            return;
        }
        let at: BTreeSet<WorkerId> = self.stays.keys().copied().collect();
        if let State::Releasing {
            round,
            successor: None,
            ..
        } = &mut self.state
        {
            out.retain(
                |o| !matches!(o, Output::Request(v, HoldRequest::Release { .. }) if at.contains(v)),
            );
            round.yes.extend(at);
            out.extend(self.tally(false));
        }
    }

    /// A pre-vote reply from `voter`, where this member made way: the
    /// voter's word changed, and it asks again, or, if it wants the hold
    /// no more or cannot ask, withdraws there. `None` for any other reply.
    pub(super) fn woken(&mut self, voter: WorkerId, reply: &HoldReply) -> Option<Vec<Output>> {
        if !matches!(reply, HoldReply::PreVote { .. })
            || self.is_attempting()
            || !self.made_way_at.contains(&voter)
        {
            return None;
        }
        Some(self.wake(voter, reply.round()))
    }

    /// The link to `voter` closed, or it went out of reach: the pre-vote
    /// that waited there for this member's turn is gone, and it asks
    /// again if it made way there.
    pub(super) fn made_way_ends(&mut self, voter: WorkerId) -> Vec<Output> {
        match self.made_way_at.contains(&voter) {
            true => {
                self.made_way_at.clear();
                self.resume()
            }
            false => Vec::new(),
        }
    }

    /// Asks again after making way, now if idle and once idle otherwise.
    /// If it asks nothing, a pre-vote of `round` that may wait at `voter`
    /// or name this member there is withdrawn.
    fn wake(&mut self, voter: WorkerId, round: RoundId) -> Vec<Output> {
        self.made_way_at.clear();
        let out = self.resume();
        if !out.is_empty() || !self.is_idle() {
            return out;
        }
        self.open.remove(&voter);
        vec![Output::Withdraw(voter, round)]
    }
}
