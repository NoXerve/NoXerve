//! What a hold hears from other candidates: a `back`, ranked in this
//! worker's own view, and a `take-over`. A `back` from a worker outside
//! that view waits until the view holds the sender.

use super::*;

impl HoldRt {
    /// Hands `message` from `from` to the candidate. Ranks from two views
    /// do not compare: the holder ranks the sender of a back in its own
    /// view, beside its own rank there, and keeps the back of a sender
    /// outside that view until the view holds it.
    pub(super) fn take_peer(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        message: PeerMessage,
    ) {
        let message = match message {
            PeerMessage::Back {
                version,
                incarnation,
                token,
                claims,
                rank,
            } => {
                let Some(ranked) = self.ranked(mesh).rank(from) else {
                    let back = PeerMessage::Back {
                        rank,
                        version,
                        incarnation,
                        token,
                        claims,
                    };
                    st.unranked.insert(from, back);
                    return;
                };
                PeerMessage::Back {
                    rank: ranked as u32,
                    version,
                    incarnation,
                    token,
                    claims,
                }
            }
            other => other,
        };
        // A lent hold stays with its lessee: the lending ends only as
        // protocol.md section 9.5.1 says.
        let lent_away =
            st.lent && matches!(message, PeerMessage::Back { .. }) && Self::holding(st).is_some();
        if let Some(c) = st.candidate_mut()
            && !lent_away
        {
            let out = c.handle_peer(from, message);
            self.run(mesh, st, out);
        }
    }

    /// Takes the kept backs of workers that the view holds now.
    pub(super) fn take_ranked(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let ranked = self.ranked(mesh);
        let now: Vec<WorkerId> = (st.unranked.keys())
            .copied()
            .filter(|&w| ranked.rank(w).is_some())
            .collect();
        for from in now {
            if let Some(back) = st.unranked.remove(&from) {
                self.take_peer(mesh, st, from, back);
            }
        }
    }

    /// Takes in that `from` announced it holds under `token`, by
    /// `certificate`. Only a certified announcement counts: a member that
    /// invents an epoch stops no holder. Without a candidate to check it,
    /// the newest one waits for it, in `unheard`.
    pub(super) fn take_holder(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        token: Token,
        certificate: Certificate,
        of: Option<Vec<WorkerId>>,
    ) {
        let Some(candidate) = st.candidate.as_ref() else {
            if st.unheard.as_ref().is_none_or(|u| token >= u.1) {
                st.unheard = Some((from, token, certificate, of));
            }
            return;
        };
        if !candidate.certified(&certificate) {
            return;
        }
        let newest = st.holder.is_none_or(|(_, t)| token >= t);
        if newest && st.holder != Some((from, token)) {
            st.holder = Some((from, token));
            let _ = self.events.send(HoldEvent::Holder(from, token));
        }
        self.take_certificate(mesh, st, certificate, of.as_deref());
        // Only a worker that ranks before the holder tells it again that it
        // is back: the holder hands the hold to that one. Those after it
        // would tell it nothing it can act on, and there may be a whole
        // group of them.
        if self.ranks_before(mesh, from)
            && let Some(c) = st.candidate_mut()
        {
            let out = c.holder_heard(from);
            self.run(mesh, st, out);
        }
    }
}
