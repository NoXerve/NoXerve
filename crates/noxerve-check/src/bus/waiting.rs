//! The waiting law of the bus: a candidate never waits at a voter for an
//! answer that nothing will bring.
//!
//! If a candidate believes that its pre-vote of round `r` waits at voter
//! `v` ([`HoldCandidate::waits_at`]), then `v` keeps that pre-vote, waiting
//! or named ([`HoldVoter::kept_round`]), or the last that `v` said of it
//! was no refusal that makes it wait, or the candidate is yet to hear that
//! its link to `v` closed. What the voter said last may still be on its
//! way: the candidate is told either way. A
//! voter that drops or ignores a waiting pre-vote any other way leaves the
//! candidate waiting for good, where the hold may need that voter: the law
//! fails at that step, not later as a run that never gets a holder.

use noxerve_placement::WorkerId;

use noxerve_replication::hold::{HoldReply, Refusal};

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
            let told = self.said.get(&(v, client)) != Some(&(round, true));
            if kept == Some(round) || told || self.closing_to(client, v) {
                continue;
            }
            self.waiting_broken = true;
            let now = self.now;
            self.errors.push(format!(
                "waiting, at {now} µs: {client} believes its pre-vote of {round:?} waits at {v}, \
                 which keeps {kept:?}, and nothing under way tells {client} otherwise"
            ));
            return;
        }
    }

    /// Whether `client` is yet to hear that its link to `voter` closed.
    fn closing_to(&self, client: WorkerId, voter: WorkerId) -> bool {
        (self.queue.values())
            .any(|ev| matches!(ev, Ev::LinkClosed(c, v) if *c == client && *v == voter))
    }

    /// Takes in what a voter says to a candidate: of a pre-vote, its round,
    /// and whether the answer makes the candidate wait there.
    pub(super) fn say(&mut self, voter: WorkerId, client: WorkerId, msg: &Msg) {
        if let Msg::HoldReply(r) = msg
            && let HoldReply::PreVote { round, refusal, .. } = r.reply
        {
            let waits = matches!(refusal, Some(Refusal::Held { holder }) if holder != client);
            self.said.insert((voter, client), (round, waits));
        }
    }
}
