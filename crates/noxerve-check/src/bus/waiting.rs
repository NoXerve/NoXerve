//! The waiting law of the bus: a candidate never waits at a voter for an
//! answer that nothing will bring.
//!
//! If a candidate believes that its pre-vote of round `r` waits at voter
//! `v` ([`HoldCandidate::waits_at`]), then `v` keeps that pre-vote, waiting
//! or named ([`HoldVoter::kept_round`]), or an answer of `v` to it is on its
//! way, or the candidate is yet to hear that its link to `v` closed. A
//! voter that drops or ignores a waiting pre-vote any other way leaves the
//! candidate waiting for good, where the hold may need that voter: the law
//! fails at that step, not later as a run that never gets a holder.

use noxerve_placement::WorkerId;

use super::{Bus, Ev, Msg};

#[cfg(doc)]
use noxerve_replication::hold::{HoldCandidate, HoldVoter};

impl Bus {
    /// Checks the waiting law, and records the first break of it.
    pub(super) fn check_waiting(&mut self) {
        if self.waiting_broken {
            return;
        }
        let mut beliefs = Vec::new();
        for (&id, node) in &self.nodes {
            let Some((round, waits)) = (node.client.as_ref()).and_then(|c| c.candidate.waits_at())
            else {
                continue;
            };
            beliefs.extend(waits.iter().map(|&v| (id, v, round)));
        }
        for (client, v, round) in beliefs {
            let voter = self.nodes.get(&v).and_then(|n| n.voter.as_ref());
            let kept = voter.and_then(|voter| voter.kept_round(client));
            if kept == Some(round) || self.telling(client, v, round) {
                continue;
            }
            self.waiting_broken = true;
            self.errors.push(format!(
                "waiting: {client} believes its pre-vote of {round:?} waits at {v}, \
                 which keeps {kept:?}, and nothing under way tells {client} otherwise"
            ));
            return;
        }
    }

    /// Whether an answer of `voter` to `client`'s pre-vote of `round`, or
    /// the news that their link closed, is on its way to `client`.
    fn telling(
        &self,
        client: WorkerId,
        voter: WorkerId,
        round: noxerve_replication::hold::RoundId,
    ) -> bool {
        self.queue.values().any(|ev| match ev {
            Ev::Deliver { from, to, msg, .. } => {
                *from == voter
                    && *to == client
                    && matches!(&**msg, Msg::HoldReply(r) if r.reply.round() == round)
            }
            Ev::LinkClosed(c, v) => *c == client && *v == voter,
            _ => false,
        })
    }
}
