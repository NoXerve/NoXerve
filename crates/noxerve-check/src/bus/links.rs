//! The links of the simulation bus: what they lose, duplicate and delay,
//! and what they tell a candidate about a voter it can't reach. Which link
//! carries a hold message is [`HoldLinks`](super::hold_links::HoldLinks)'s
//! to say.

use noxerve_placement::WorkerId;

use super::hold_links::Carry;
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

    /// The client and the voter at the ends of a hold message from `from`
    /// to `to`, if it is one.
    fn ends(from: WorkerId, to: WorkerId, msg: &Msg) -> Option<(WorkerId, WorkerId)> {
        match msg {
            Msg::Hold(_) | Msg::Withdraw(_) => Some((from, to)),
            Msg::HoldReply(_) => Some((to, from)),
            _ => None,
        }
    }

    /// The link between `client` and `voter` closes, if one is open, and
    /// both ends hear of that some time later, the voter first.
    pub(super) fn close(&mut self, client: WorkerId, voter: WorkerId) {
        if let Some(id) = self.links.close(client, voter) {
            self.closing(client, voter, id);
        }
    }

    /// Both ends hear that link `id` closed, some time from now.
    fn closing(&mut self, client: WorkerId, voter: WorkerId, id: u64) {
        let (_, hi) = self.p.delay;
        let t = self.now + self.rng.range(hi, 4 * hi);
        self.at(t, Ev::VoterLinkClosed(voter, client, id));
        self.at(t, Ev::LinkClosed(client, voter));
    }

    /// Sends a message: a hold message on the open link between its client
    /// and voter, one that opens for it, or none ([`HoldLinks`]). A request
    /// that no way takes arrives nowhere, and the sender's links say so
    /// some time later.
    pub(super) fn send(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        let carry = match Self::ends(from, to, &msg) {
            Some((client, voter)) => Some(self.links.send(client, voter, self.way(from, to))),
            None => None,
        };
        self.carry(from, to, msg, carry);
    }

    /// Sends a voter's answer on the link `link` that the pre-vote came on,
    /// if that link is still open: else it arrives nowhere.
    pub(super) fn answer_on(&mut self, from: WorkerId, to: WorkerId, msg: Msg, link: Option<u64>) {
        self.say(from, to, &msg);
        let carry = link
            .filter(|&id| self.links.is_open(id))
            .map_or(Carry::NoWay, Carry::On);
        self.carry(from, to, msg, Some(carry));
    }

    fn carry(&mut self, from: WorkerId, to: WorkerId, msg: Msg, carry: Option<Carry>) {
        self.report.messages += 1;
        // Once healed, the core's links lose and duplicate nothing; the
        // servers outside it are down.
        let healthy = self.healed.is_some();
        let p = self.p;
        if carry == Some(Carry::NoWay) {
            if let Msg::Hold(r) = &msg {
                let (_, hi) = p.delay;
                let t = self.now + self.rng.range(hi, 4 * hi);
                self.at(t, Ev::NoWay(from, to, r.round()));
            }
            return;
        }
        let cut = self.cut(from, to);
        let rng = match msg {
            Msg::Epoch(_) | Msg::EpochReply(_) => &mut self.erng,
            Msg::Register(_) | Msg::RegisterReply(_) => &mut self.rrng,
            _ => &mut self.rng,
        };
        if !healthy && (cut || rng.chance(p.loss)) {
            // A hold message is lost with its link, which closes.
            if let Some(Carry::On(id)) = carry
                && let Some((client, voter, id)) = self.links.lose(id)
            {
                self.closing(client, voter, id);
            }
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
                    msg: Box::new(msg.clone()),
                    carry,
                },
            );
        }
    }
}
