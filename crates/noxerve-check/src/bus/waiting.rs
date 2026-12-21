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
use crate::waits_model::makes_wait;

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
            let told = !matches!(
                self.said.get(&(v, client)),
                Some(&(r, refusal)) if r == round && makes_wait(client, refusal)
            );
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
        self.check_told();
    }

    /// The told law: each client whose pre-vote waits at a voter where a
    /// member that it ranks before holds heard last from that voter, of
    /// that pre-vote, that this member holds, or a close of its link is on
    /// its way. It then claims the hold, and the holder makes way, also
    /// one that only keeps an epoch there; told nothing, it may wait there
    /// for good.
    fn check_told(&mut self) {
        let mut broken = None;
        'voters: for (&v, node) in &self.nodes {
            let Some(voter) = node.voter.as_ref() else {
                continue;
            };
            let Some(holder) = voter.holding().map(|h| h.worker) else {
                continue;
            };
            for client in voter.waiting() {
                let round = voter.kept_round(client);
                let said = self.said.get(&(v, client)).copied();
                if !voter.ranks_before(client, holder)
                    || said.is_some_and(|s| {
                        Some(s.0) == round && s.1 == Some(Refusal::Held { holder })
                    })
                    || self.closing_to(client, v)
                    || self.voter_closing(v, client)
                {
                    continue;
                }
                broken = Some(format!(
                    "told, at {} µs: {client} waits at {v} with {round:?}, where {holder} holds \
                     and {client} ranks before it, and {v} said last {said:?}",
                    self.now
                ));
                break 'voters;
            }
        }
        if let Some(e) = broken {
            self.waiting_broken = true;
            self.errors.push(e);
        }
    }

    /// Whether `voter` is yet to take in that its link to `client` closed.
    fn voter_closing(&self, voter: WorkerId, client: WorkerId) -> bool {
        (self.queue.values())
            .any(|ev| matches!(ev, Ev::VoterLinkClosed(v, c, _) if *v == voter && *c == client))
    }

    /// Whether `client` is yet to hear that its link to `voter` closed.
    fn closing_to(&self, client: WorkerId, voter: WorkerId) -> bool {
        (self.queue.values())
            .any(|ev| matches!(ev, Ev::LinkClosed(c, v) if *c == client && *v == voter))
    }

    /// Takes in what a voter says to a candidate: of a pre-vote, its round,
    /// and whether the answer makes the candidate wait there.
    pub(super) fn say(&mut self, voter: WorkerId, client: WorkerId, msg: &Msg) {
        // The answer of a pre-vote other than the one the voter keeps for
        // the candidate says nothing of the one that waits there: a probe,
        // or a late or a refused pre-vote.
        if let Msg::HoldReply(r) = msg
            && let HoldReply::PreVote { round, refusal, .. } = r.reply
        {
            let kept = (self.nodes.get(&voter))
                .and_then(|n| n.voter.as_ref())
                .and_then(|v| v.kept_round(client));
            if kept.is_some_and(|k| k != round) {
                return;
            }
            self.said.insert((voter, client), (round, refusal));
        }
    }
}
