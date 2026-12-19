//! The links of the simulation bus: what they lose, duplicate and delay,
//! and what they tell a candidate about a voter it can't reach.

use noxerve_placement::WorkerId;

use super::{Bus, Ev, Msg};

impl Bus {
    /// The partition takes what `from` sends to `to`.
    pub(super) fn cut(&self, from: WorkerId, to: WorkerId) -> bool {
        let Some((side, one_way)) = &self.partition else {
            return false;
        };
        let (a, b) = (side.contains(&from), side.contains(&to));
        if *one_way { a && !b } else { a != b }
    }

    /// A link between the two can open: both are up, and nothing cuts them
    /// off in either direction.
    fn way(&self, a: WorkerId, b: WorkerId) -> bool {
        let cut = self.healed.is_none() && (self.cut(a, b) || self.cut(b, a));
        !cut && self.nodes.get(&b).is_some_and(|n| n.up)
    }

    /// A message between a candidate and a voter is lost: its link closes
    /// with it.
    pub(super) fn lost(&mut self, from: WorkerId, to: WorkerId, msg: &Msg) {
        let (client, voter) = match msg {
            Msg::Hold(_) | Msg::Withdraw(_) => (from, to),
            Msg::HoldReply(_) => (to, from),
            _ => return,
        };
        self.close(client, voter);
    }

    /// The link between `client` and `voter` closes, and both ends hear of
    /// that some time later, the voter first.
    pub(super) fn close(&mut self, client: WorkerId, voter: WorkerId) {
        let (_, hi) = self.p.delay;
        let t = self.now + self.rng.range(hi, 4 * hi);
        self.at(t, Ev::VoterLinkClosed(voter, client));
        self.at(t, Ev::LinkClosed(client, voter));
    }

    /// Sends a message. A request to a voter that the sender has no way to
    /// is lost, and the sender's links say so some time later.
    pub(super) fn send(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        self.report.messages += 1;
        // Once healed, the core's links lose and duplicate nothing; the
        // servers outside it are down.
        let healthy = self.healed.is_some();
        let cut = self.cut(from, to);
        let p = self.p;
        if let Msg::Hold(r) = &msg
            && !self.way(from, to)
        {
            let (_, hi) = p.delay;
            let t = self.now + self.rng.range(hi, 4 * hi);
            let (voter, round) = (to, r.round());
            self.at(t, Ev::NoWay(from, voter, round));
        }
        let rng = match msg {
            Msg::Epoch(_) | Msg::EpochReply(_) => &mut self.erng,
            Msg::Register(_) | Msg::RegisterReply(_) => &mut self.rrng,
            _ => &mut self.rng,
        };
        if !healthy && (cut || rng.chance(p.loss)) {
            self.lost(from, to, &msg);
            return;
        }
        let copies = if !healthy && rng.chance(p.duplicate) {
            2
        } else {
            1
        };
        let mut delays = [0; 2];
        for d in delays.iter_mut().take(copies) {
            let (lo, hi) = p.delay;
            *d = if rng.chance(p.slow_share) {
                rng.range(lo, p.slow)
            } else {
                rng.range(lo, hi)
            };
        }
        for &delay in &delays[..copies] {
            let t = self.now + delay;
            self.at(
                t,
                Ev::Deliver {
                    from,
                    to,
                    msg: msg.clone(),
                },
            );
        }
    }
}
