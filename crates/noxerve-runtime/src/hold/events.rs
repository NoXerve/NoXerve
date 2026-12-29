//! What a hold hears of the rest of its worker: links that close and open,
//! what membership says, and membership's heartbeat. A holder acts on these
//! alone, and an idle hold sends nothing.

use super::*;

impl HoldRt {
    /// Takes in a membership event: the voter's verdicts on other workers'
    /// lifetimes, voters that came back or went out of reach, and a
    /// suspicion of this worker's own, after which a holder asks the voters
    /// at once whether it still has the hold.
    pub(crate) fn member_event(&self, mesh: &Arc<Mesh>, event: &MemberEvent) {
        match *event {
            MemberEvent::Joined(id, start) | MemberEvent::Recovered(id, start) => {
                self.desk.verdict(id, start, Verdict::Alive);
                self.tell_reach(mesh, &mut self.lock());
                self.back(mesh, id);
            }
            MemberEvent::Suspected(id, start) => self.desk.verdict(id, start, Verdict::Suspect),
            MemberEvent::Died(id, start) | MemberEvent::Left(id, start) => {
                self.desk.verdict(id, start, Verdict::Dead);
                // Nothing that start asked is decided later.
                self.drop_kept(id, |kept| start.is_none_or(|s| kept.incarnation <= s));
                self.waits(id, |w| w.asks = None);
                self.answer_waiting(mesh);
                let mut st = self.lock();
                st.unranked.remove(&id);
                self.move_lost(mesh, &mut st, id);
                self.tell_reach(mesh, &mut st);
            }
            MemberEvent::Reach => self.tell_reach(mesh, &mut self.lock()),
            MemberEvent::Refuted { .. } => self.step(mesh, HoldCandidate::suspected),
            MemberEvent::Updated(_) => {}
        }
        // The view changed: requests the voter keeps may be ones it can no
        // longer come to decide.
        self.refuse_kept_if_unable(mesh);
        #[cfg(test)]
        self.heard();
    }

    /// Link `link` to `worker` closed, and with it what it carried and
    /// nobody answered yet: a pre-vote that waited on it at the voter, and
    /// one of the candidate's that waited at the voter on the other end.
    pub(crate) fn link_closed(&self, mesh: &Arc<Mesh>, worker: WorkerId, link: u64) {
        self.desk.link_closed((worker, link));
        // An ask for moves it kept goes: the asker asks again.
        self.waits(worker, |w| w.asks = None);
        {
            let mut st = self.lock();
            st.told.forget(worker);
            self.move_lost(mesh, &mut st, worker);
            self.asks_closed(mesh, &mut st, worker);
        }
        self.answer_waiting(mesh);
        self.step(mesh, |c| c.link_closed(worker));
    }

    /// `worker` may answer this worker's move no more. A move it is a voter
    /// of ends, and this worker moves again after its wait.
    fn move_lost(&self, mesh: &Arc<Mesh>, st: &mut RtState, worker: WorkerId) {
        if let Some(mover) = st.mover.as_mut() {
            mover.lost(worker);
            self.after_move(mesh, st);
        }
    }

    /// Sends the answers to waiting pre-votes that are due now.
    pub(super) fn answer_due(&self, mesh: &Arc<Mesh>) {
        let own = self.post_due(mesh, self.desk.due());
        if own.is_empty() {
            return;
        }
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        for reply in own {
            self.take_own(mesh, &mut st, reply);
        }
    }

    /// There may be a way to `worker` again: a link to it opened, or
    /// membership has it back. A holder tells it that it holds, as it may
    /// have missed that, and asks it if it lacks its vote. A waiting
    /// candidate that voters named it to, and that ranks before it, tells
    /// it again that it is back, as the first `back` may have found no way.
    pub(crate) fn back(&self, mesh: &Arc<Mesh>, worker: WorkerId) {
        let voters = {
            let mut st = self.lock();
            st.told.forget(worker);
            self.asks_back(mesh, &mut st, worker);
            st.voters.clone().unwrap_or_default()
        };
        if let Some(certificate) = self.certificate()
            && self.scoped(mesh).contains(worker)
        {
            let shown = Some((&certificate, voters.as_slice()));
            self.tell_holder(mesh, worker, certificate.token, shown);
        }
        self.step(mesh, |c| c.voter_back(worker));
        if self.ranks_before(mesh, worker) {
            self.step(mesh, |c| c.holder_heard(worker));
        }
    }

    /// Membership's heartbeat, the one rhythm of an idle worker: an
    /// unconfirmed holder asks the voters in reach again whose vote it
    /// lacks. A way to one may be back although neither membership nor a
    /// link says so.
    pub(crate) fn heartbeat(&self, mesh: &Arc<Mesh>) {
        let mut st = self.lock();
        if (st.candidate.as_ref()).is_some_and(HoldCandidate::is_unconfirmed) {
            self.tell_reach(mesh, &mut st);
        }
        drop(st);
        self.step(mesh, HoldCandidate::heartbeat);
    }

    /// Steps the candidate, if there is one, and carries out what it gives.
    fn step(&self, mesh: &Arc<Mesh>, f: impl FnOnce(&mut HoldCandidate) -> Vec<Output>) {
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        if let Some(c) = st.candidate_mut() {
            let out = f(c);
            self.run(mesh, &mut st, out);
        }
    }

    /// Tells the candidate which voters are out of reach: a release that
    /// the others can no longer finish ends, and a holder that cannot be
    /// confirmed stops. It tells it too which members membership has in
    /// its view and out of reach, for which voters that name them count
    /// out of reach as well; a member that membership says is dead is not
    /// one of them, as its voters free themselves.
    pub(super) fn tell_reach(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let Some(voters) = st.voters.as_ref().filter(|_| !st.stopped) else {
            return;
        };
        let settled = self.settled(mesh);
        let others = voters.iter().copied().filter(|&w| w != self.me);
        let reach = mesh.with_membership(|ms| {
            // A voter that membership does not know is one it has yet to
            // hear of, or one that died long ago.
            let known = |&w: &WorkerId| settled || ms.status(w).is_some();
            let gone = |w: &WorkerId| ms.is_out_of_reach(*w);
            let apart = (ms.members())
                .filter(|m| m.status.in_view() && ms.is_out_of_reach(m.id))
                .map(|m| m.id);
            (others.filter(known).filter(gone).collect(), apart.collect())
        });
        if let Some((gone, apart)) = reach
            && let Some(c) = st.candidate_mut()
        {
            let mut out = c.voters_out_of_reach(gone);
            out.extend(c.members_apart(apart));
            self.run(mesh, st, out);
        }
    }
}
