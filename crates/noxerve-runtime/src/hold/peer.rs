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
}
