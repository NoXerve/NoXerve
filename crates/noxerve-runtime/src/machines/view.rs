//! The `view` state machine: membership, the view it gives, what the
//! program last heard about each member, and the first view's completion.
//!
//! It takes the pacer's ticks and runs a membership round every
//! [`ROUND_TICKS`] of them, takes membership frames, and the program's new
//! metadata and its leave. It gives membership frames to send, the events
//! the program hears, and the view changes and member events that the
//! other parts of the worker act on.
//!
//! **The first view's completion.** Right after a worker joins, its view
//! fills in as gossip arrives. The view is complete once all of these
//! hold, checked after every step:
//!
//! 1. The worker's membership join finished: the member it joined through
//!    answered with its member list. A worker that started a group has
//!    nothing to wait for; its view is complete at once.
//! 2. Every worker named in the join answer ([`crate::Admitted::members`])
//!    is in the view, or the worker learned that it died or left.
//! 3. The view's member set then stayed the same for one full round of
//!    membership.
//!
//! It is given once, as [`Output::Complete`].

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_membership::{Event as MemberEvent, Input as MemberInput, Membership, Message, Meta};
use noxerve_placement::{View, WorkerId};

use super::pacer::{Every, PACE};
use crate::wire::META_HEALTH;
use crate::worker::{Event, Gone, Health, PeerInfo};

/// The time between two membership rounds.
pub(crate) const ROUND: std::time::Duration = std::time::Duration::from_secs(1);

/// The ticks of the pacer between two membership rounds.
pub(crate) const ROUND_TICKS: u64 = (ROUND.as_millis() / PACE.as_millis()) as u64;

/// Every this many rounds, the worker collects the effect records it wrote.
pub(crate) const SWEEP_ROUNDS: u64 = 10;

/// One input to the `view` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// Join through the members at these addresses, in their order, or start
    /// a group with none. The first input.
    Join(Vec<String>),
    /// A tick of the pacer.
    Tick,
    /// A call waits for an answer of this member longer than it should.
    CheckOn(WorkerId),
    /// A membership frame from member `from`, on link `link`.
    Receive {
        /// The sender, as its link proved.
        from: WorkerId,
        /// The link it came on: an answer to a worker not yet in the member
        /// list goes back on it.
        link: u64,
        /// The message.
        message: Message,
    },
    /// This worker's metadata changed.
    SetMeta(Meta),
    /// Leave the group.
    Leave,
    /// Once left, keep detecting the failures of these members: those whose
    /// links still hold frames for them.
    Watch(BTreeSet<WorkerId>),
    /// A join request to this address could not go out.
    Unreachable(String),
}

/// One output of the `view` state machine, in the order it takes effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Send a membership message: to member `to` over its link, to the
    /// address `addr` (opening a link), or back on link `via`.
    Send {
        /// The receiver, when known.
        to: Option<WorkerId>,
        /// The receiver's address, when known.
        addr: Option<String>,
        /// The link the message answers, when neither is known.
        via: Option<u64>,
        /// The message.
        message: Message,
    },
    /// The view is now this one.
    ViewChanged(View),
    /// What membership said about a member, for the parts of the worker
    /// that act on it (holds).
    Member(MemberEvent),
    /// A member died or left: its pooled link goes.
    Gone(WorkerId),
    /// An event for the program.
    Event(Event),
    /// This worker's own join completed.
    InGroup,
    /// A membership round ended.
    Round,
    /// Collect the effect records this worker wrote.
    Sweep,
    /// The first view is complete: see the module documentation.
    Complete(View),
}

/// The `view` state machine. See the module documentation.
#[derive(Clone)]
pub(crate) struct ViewMachine {
    me: WorkerId,
    membership: Membership,
    /// What the program last heard about each member, so that it hears of
    /// an update only when the addresses or the detail changed.
    reported: BTreeMap<WorkerId, PeerInfo>,
    round: Every,
    rounds: u64,
    /// The members the join answer named; `None` for a worker that
    /// started a group.
    listed: Option<Vec<WorkerId>>,
    /// The members of the view, and the round they were first seen in,
    /// once the other conditions hold.
    stable: Option<(Vec<WorkerId>, u64)>,
    complete: bool,
}

impl ViewMachine {
    /// The members the join answer listed that the joined membership has
    /// no record of, while they hold the first view back: buried by the
    /// group before this worker joined.
    #[cfg(test)]
    pub(crate) fn unrecorded(&self) -> Vec<WorkerId> {
        let m = &self.membership;
        let listed = self.listed.iter().flatten().copied();
        let held = m.is_joined() && !self.complete;
        listed.filter(|&w| held && m.status(w).is_none()).collect()
    }

    /// The machine of a worker whose membership is `membership`, which
    /// joined a group whose join answer named `listed` (`None` if it
    /// starts the group).
    pub(crate) fn new(membership: Membership, listed: Option<Vec<WorkerId>>) -> Self {
        Self {
            me: membership.id(),
            membership,
            reported: BTreeMap::new(),
            round: Every::new(ROUND_TICKS),
            rounds: 0,
            listed,
            stable: None,
            complete: false,
        }
    }

    /// The membership state machine, to read from.
    pub(crate) fn membership(&self) -> &Membership {
        &self.membership
    }

    /// Takes `listed` for the members the join answer named, as a worker
    /// in limbo that joined again does; `None` if it starts the group.
    pub(crate) fn relist(&mut self, listed: Option<Vec<WorkerId>>) {
        self.listed = listed;
    }

    /// The other members of the view that do not serve as usual, by id.
    pub(crate) fn unwell(&self) -> Vec<(WorkerId, Health)> {
        (self.membership.members())
            .filter(|m| m.status.in_view())
            .map(|m| {
                (
                    m.id,
                    Health::of_meta(m.meta.get(META_HEALTH).map(String::as_str)),
                )
            })
            .filter(|&(_, health)| health != Health::Serving)
            .collect()
    }

    /// What the group knows about worker `id`.
    pub(crate) fn peer_info(&self, id: WorkerId) -> Option<PeerInfo> {
        let m = self.membership.member(id)?;
        Some(PeerInfo::from_meta(id, m.addr, m.meta))
    }

    /// Turns what membership gave into outputs.
    fn absorb(&mut self, o: noxerve_membership::Output, via: Option<u64>, out: &mut Vec<Output>) {
        if !o.events.is_empty() {
            let view = self.membership.view();
            out.push(Output::ViewChanged(view.clone()));
            let mut changed = false;
            for event in o.events {
                let emitted = match event {
                    MemberEvent::Joined(id, _) => self.peer_info(id).map(|info| {
                        self.reported.insert(id, info.clone());
                        Event::Joined(info)
                    }),
                    // Only a change the program can see: other metadata,
                    // such as the relays a member lists, changes quietly.
                    MemberEvent::Updated(id) if id != self.me => self
                        .peer_info(id)
                        .filter(|info| {
                            self.reported.insert(id, info.clone()).as_ref() != Some(info)
                        })
                        .map(Event::Updated),
                    MemberEvent::Died(id, _) => Some(Event::Left {
                        worker: id,
                        how: Gone::Failed,
                    }),
                    MemberEvent::Left(id, _) => Some(Event::Left {
                        worker: id,
                        how: Gone::Left,
                    }),
                    _ => None,
                };
                changed |= matches!(
                    event,
                    MemberEvent::Joined(..) | MemberEvent::Died(..) | MemberEvent::Left(..)
                );
                let gone = match event {
                    MemberEvent::Died(id, _) | MemberEvent::Left(id, _) => Some(id),
                    _ => None,
                };
                out.push(Output::Member(event));
                if let Some(id) = gone {
                    self.reported.remove(&id);
                    out.push(Output::Gone(id));
                }
                if let Some(e) = emitted {
                    out.push(Output::Event(e));
                }
            }
            if changed {
                out.push(Output::Event(Event::ViewChanged(view)));
            }
        }
        for m in o.messages {
            out.push(Output::Send {
                to: m.to,
                addr: m.addr,
                via,
                message: m.message,
            });
        }
    }

    /// Gives [`Output::Complete`] once the first view is complete.
    fn settle(&mut self, out: &mut Vec<Output>) {
        if self.complete {
            return;
        }
        let view = self.membership.view();
        let Some(listed) = &self.listed else {
            self.complete = true;
            out.push(Output::Complete(view));
            return;
        };
        let m = &self.membership;
        let ready = m.is_joined()
            && listed
                .iter()
                .all(|&id| id == m.id() || m.status(id).is_some());
        let round = m.round();
        if !ready {
            self.stable = None;
        } else if let Some((members, since)) = &self.stable
            && members == view.members()
        {
            // A full round: the round it was first seen in ended, and the
            // next one too.
            if round >= since + 2 {
                self.complete = true;
                out.push(Output::Complete(view));
            }
        } else {
            self.stable = Some((view.members().to_vec(), round));
        }
    }
}

impl Machine for ViewMachine {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        let mut o = Vec::with_capacity(1);
        let mut via = None;
        let mut round = false;
        match input {
            Input::Join(seeds) => {
                self.membership
                    .step(MemberInput::JoinInOrder(seeds), &mut o);
                out.push(Output::ViewChanged(self.membership.view()));
            }
            Input::Tick => {
                if self.round.tick() {
                    self.membership.step(MemberInput::Tick, &mut o);
                    round = true;
                }
            }
            Input::CheckOn(member) => self.membership.step(MemberInput::CheckOn(member), &mut o),
            Input::Receive {
                from,
                link,
                message,
            } => {
                let joining = !self.membership.is_joined();
                self.membership
                    .step(MemberInput::Receive { from, message }, &mut o);
                if joining && self.membership.is_joined() {
                    out.push(Output::InGroup);
                }
                via = Some(link);
            }
            Input::SetMeta(meta) => self.membership.step(MemberInput::SetMeta(meta), &mut o),
            Input::Leave => self.membership.step(MemberInput::Leave, &mut o),
            Input::Watch(members) => self.membership.step(MemberInput::Watch(members), &mut o),
            Input::Unreachable(addr) => {
                self.membership.step(MemberInput::Unreachable(addr), &mut o);
            }
        }
        for output in o {
            self.absorb(output, via, out);
        }
        if round {
            out.push(Output::Round);
            self.rounds += 1;
            if self.rounds.is_multiple_of(SWEEP_ROUNDS) {
                out.push(Output::Sweep);
            }
        }
        self.settle(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::law;
    use noxerve_membership::Config;
    use noxerve_placement::draw::{DrawKey, NodeDraws};

    fn addr(id: WorkerId) -> String {
        format!("quic://10.0.0.{id}:43100")
    }

    fn machine(id: WorkerId) -> ViewMachine {
        let membership = Membership::new(
            id,
            addr(id),
            Meta::new(),
            Config::default(),
            NodeDraws::new(DrawKey::derive(b"view machine"), id, 1),
        );
        ViewMachine::new(membership, (id != 1).then(|| vec![1]))
    }

    /// A seeded run of `n` workers that join through worker 1, ticked
    /// together: the inputs that worker `who` took, and every output of
    /// it, in order.
    fn run(seed: u64, n: u64, ticks: usize, who: WorkerId) -> (Vec<Input>, Vec<Output>) {
        run_listed(seed, n, ticks, who, None)
    }

    /// [`run`], with worker `who` joined by an answer that lists `listed`,
    /// if that is given.
    fn run_listed(
        seed: u64,
        n: u64,
        ticks: usize,
        who: WorkerId,
        listed: Option<Vec<WorkerId>>,
    ) -> (Vec<Input>, Vec<Output>) {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut machines: Vec<ViewMachine> = (1..=n).map(machine).collect();
        if listed.is_some() {
            machines[(who - 1) as usize].relist(listed);
        }
        let (mut taken, mut gave) = (Vec::new(), Vec::new());
        let mut queue: Vec<(WorkerId, Input)> = (1..=n)
            .map(|id| {
                let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
                (id, Input::Join(seeds))
            })
            .collect();
        for _ in 0..ticks {
            queue.extend((1..=n).map(|id| (id, Input::Tick)));
            while !queue.is_empty() {
                let (to, input) = queue.remove((next() % queue.len() as u64) as usize);
                if to == who {
                    taken.push(input.clone());
                }
                let mut out = Vec::new();
                machines[(to - 1) as usize].step(input, &mut out);
                for o in out {
                    if to == who {
                        gave.push(o.clone());
                    }
                    if let Output::Send {
                        to: target,
                        addr: a,
                        message,
                        via,
                    } = o
                    {
                        let target = target
                            .or_else(|| (1..=n).find(|&id| a.as_deref() == Some(&addr(id))))
                            .or(via.map(|link| link as WorkerId));
                        if let Some(target) = target {
                            queue.push((
                                target,
                                Input::Receive {
                                    from: to,
                                    link: to,
                                    message,
                                },
                            ));
                        }
                    }
                }
            }
        }
        (taken, gave)
    }

    #[test]
    fn the_view_machine_obeys_the_laws_of_state_machines() {
        for seed in 0..8 {
            let (inputs, _) = run(seed, 3, 5 * ROUND_TICKS as usize, 2);
            law::determinism(|| machine(2), &inputs).unwrap_or_else(|d| panic!("seed {seed}: {d}"));
        }
        let (inputs, _) = run(1, 3, ROUND_TICKS as usize + 3, 2);
        let inputs: Vec<Input> = inputs.into_iter().filter(|i| *i != Input::Tick).collect();
        law::whole_state(machine(2), &inputs).unwrap();
    }

    #[test]
    fn a_worker_that_starts_a_group_has_a_complete_view_at_once() {
        let mut m = machine(1);
        let mut out = Vec::new();
        m.step(Input::Join(vec![]), &mut out);
        assert!(out.iter().any(|o| matches!(o, Output::Complete(_))));
        out.clear();
        m.step(Input::Tick, &mut out);
        assert!(!out.iter().any(|o| matches!(o, Output::Complete(_))));
    }

    #[test]
    fn a_joiner_completes_once_with_every_listed_worker_after_a_full_round() {
        for seed in 0..8 {
            let (_, gave) = run(seed, 3, 6 * ROUND_TICKS as usize, 3);
            let complete: Vec<&View> = gave
                .iter()
                .filter_map(|o| match o {
                    Output::Complete(v) => Some(v),
                    _ => None,
                })
                .collect();
            assert_eq!(complete.len(), 1, "seed {seed}: one completion");
            assert!(complete[0].contains(1), "seed {seed}: {:?}", complete[0]);
            // Rounds ran after the join before it.
            let at = gave
                .iter()
                .position(|o| matches!(o, Output::Complete(_)))
                .unwrap();
            let rounds = gave[..at]
                .iter()
                .filter(|o| matches!(o, Output::Round))
                .count();
            assert!(rounds >= 2, "seed {seed}: complete after {rounds} rounds");
        }
    }

    /// A member that the join answer lists, and that the group buried
    /// before the joiner's membership joined, holds the first view back:
    /// the joined membership has no record of it, so it is neither in the
    /// view nor learned dead or gone, and nothing ends the wait. Worker 9
    /// here was never in the group, as a buried one is to a membership that
    /// joins after the burial. This is the open shape of a first view that
    /// waits untold, which the growth sweep counts apart as held back by a
    /// buried member (docs/protocol.md, open question 40); once an event
    /// ends the wait, this test changes.
    #[test]
    fn a_member_buried_before_a_join_holds_the_first_view_back() {
        for seed in 0..8 {
            let ticks = 12 * ROUND_TICKS as usize;
            let (_, gave) = run_listed(seed, 3, ticks, 3, Some(vec![1, 9]));
            let rounds = gave.iter().filter(|o| matches!(o, Output::Round)).count();
            assert!(rounds >= 10, "seed {seed}: {rounds} rounds");
            let in_group = gave.iter().any(|o| matches!(o, Output::InGroup));
            assert!(in_group, "seed {seed}: the joiner joined");
            let complete = gave.iter().any(|o| matches!(o, Output::Complete(_)));
            assert!(!complete, "seed {seed}: the first view completed");
        }
    }

    #[test]
    fn rounds_and_sweeps_are_counted_in_ticks() {
        let mut m = machine(1);
        m.step(Input::Join(vec![]), &mut Vec::new());
        let mut rounds = 0;
        let mut sweeps = 0;
        for _ in 0..(SWEEP_ROUNDS * ROUND_TICKS) {
            let mut out = Vec::new();
            m.step(Input::Tick, &mut out);
            rounds += out.iter().filter(|o| **o == Output::Round).count();
            sweeps += out.iter().filter(|o| **o == Output::Sweep).count();
        }
        assert_eq!(rounds as u64, SWEEP_ROUNDS);
        assert_eq!(sweeps, 1);
    }
}
