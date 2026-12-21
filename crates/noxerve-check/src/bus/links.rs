//! The links of the simulation bus: what they lose, duplicate and delay,
//! and what they tell a candidate about a voter it can't reach. Which link
//! carries a hold message, and when one opens and closes, is the links
//! machine's to say ([`Links`](noxerve_replication::links::Links)).

use noxerve_placement::WorkerId;

use noxerve_machine::Machine;
use noxerve_replication::links::{LinkInput, LinkOutput};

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

    /// Whether `msg` is a hold message, which goes on a link between a
    /// client and a voter.
    fn on_link(msg: &Msg) -> bool {
        matches!(msg, Msg::Hold(_) | Msg::Withdraw(_) | Msg::HoldReply(_))
    }

    /// Takes one input to the links machine, and has both ends of each
    /// link that closed hear of it.
    fn links(&mut self, input: LinkInput) -> Vec<LinkOutput> {
        let mut out = Vec::new();
        self.links.step(input, &mut out);
        for &o in &out {
            if let LinkOutput::Closed { id, a, b } = o {
                // Voters are 1.., clients 101..: the lesser end is the voter.
                self.closing(b, a, id);
            }
        }
        out
    }

    /// The link between `client` and `voter` closes, if one is open.
    pub(super) fn close(&mut self, client: WorkerId, voter: WorkerId) {
        self.links(LinkInput::Cut(client, voter));
    }

    /// Each link of `member` closes.
    pub(super) fn close_all(&mut self, member: WorkerId) {
        self.links(LinkInput::Down(member));
    }

    /// Whether a hold message on link `id` arrives: not if the link closed
    /// since it was sent.
    pub(super) fn arrives(&mut self, id: u64) -> bool {
        self.links(LinkInput::Arrive(id))
            .contains(&LinkOutput::Delivered(id))
    }

    /// Both ends hear that link `id` closed, some time from now, the voter
    /// first.
    fn closing(&mut self, client: WorkerId, voter: WorkerId, id: u64) {
        let (_, hi) = self.p.delay;
        let t = self.now + self.rng.range(hi, 4 * hi);
        self.at(t, Ev::VoterLinkClosed(voter, client, id));
        self.at(t, Ev::LinkClosed(client, voter));
    }

    /// Sends a message: a hold message on the open link between its client
    /// and voter, or on one that opens for it. One that no way
    /// takes arrives nowhere; for a request, the sender's links say so some
    /// time later.
    pub(super) fn send(&mut self, from: WorkerId, to: WorkerId, msg: Msg) {
        if !Self::on_link(&msg) {
            return self.carry(from, to, msg, None);
        }
        let request = matches!(msg, Msg::Hold(_));
        let way = self.way(from, to);
        let out = self.links(LinkInput::Send {
            from,
            to,
            way,
            request,
        });
        match out[..] {
            [LinkOutput::Carried { id, .. }] => self.carry(from, to, msg, Some(id)),
            _ => {
                self.report.messages += 1;
                if let Msg::Hold(r) = &msg {
                    let (_, hi) = self.p.delay;
                    let t = self.now + self.rng.range(hi, 4 * hi);
                    self.at(t, Ev::NoWay(from, to, r.round()));
                }
            }
        }
    }

    /// Sends a voter's answer on the link `link` that the pre-vote came on,
    /// if that link is still open: else it arrives nowhere.
    pub(super) fn answer_on(&mut self, from: WorkerId, to: WorkerId, msg: Msg, link: Option<u64>) {
        self.say(from, to, &msg);
        match link.filter(|&id| self.links.is_open(id)) {
            Some(id) => self.carry(from, to, msg, Some(id)),
            None => self.report.messages += 1,
        }
    }

    fn carry(&mut self, from: WorkerId, to: WorkerId, msg: Msg, link: Option<u64>) {
        self.report.messages += 1;
        // Once healed, the core's links lose and duplicate nothing; the
        // servers outside it are down.
        let healthy = self.healed.is_some();
        let p = self.p;
        let cut = self.cut(from, to);
        let rng = match msg {
            Msg::Epoch(_) | Msg::EpochReply(_) => &mut self.erng,
            Msg::Register(_) | Msg::RegisterReply(_) => &mut self.rrng,
            _ => &mut self.rng,
        };
        if !healthy && (cut || rng.chance(p.loss)) {
            // A hold message is lost with its link, which closes.
            if let Some(id) = link {
                self.links(LinkInput::Lost(id));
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
                    link,
                },
            );
        }
    }
}
