//! Late answers: what a voter answers the pre-votes it kept, once a
//! change it stored decides them, as a worker's voter sends them.

use super::*;

impl MoveModel {
    /// Sends what voter `v`, `id`, answers the pre-votes it kept now
    /// ([`HoldVoter::due`]).
    pub(super) fn due(w: &mut World, v: usize, id: WorkerId) {
        let (life, recorded) = Self::names(w, v);
        let Voter::Up(voter, _) = &mut w.voters[v] else {
            return;
        };
        while let Some((to, reply)) = voter.due() {
            let signed = SignedReply::sign(reply, to, &Instance::default(), 0, life, &ModelKey(id));
            w.net.insert(Envelope {
                from: id,
                to,
                msg: Msg::Reply(signed, life, recorded.clone()),
            });
        }
    }
}
