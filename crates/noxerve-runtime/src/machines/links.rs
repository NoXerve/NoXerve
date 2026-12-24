//! The `links` state machine: what this worker decides about its links.
//!
//! Today it holds three gates, and one wish:
//!
//! - **Dials.** After an attempt to open a link to an address fails, the
//!   address is not dialed again until the next membership round, and
//!   what was meant for it is dropped meanwhile (membership and every
//!   other sender tolerate lost messages). A link to it that opens ends
//!   that at once.
//! - **Direct links.** After a direct link to a member fails, the member is
//!   **unlinked**: until the next membership round, or news of the member
//!   (it joined, recovered or announced a new record), the worker reaches
//!   it through relays, and does not dial it as a relay either. A direct
//!   link to it that opens, from either side, ends that at once.
//!
//! Both gates end on events, never on a count of ticks or rounds: the
//! membership round is the one rhythm, and the next one tries again.
//! - **Relays with no path.** A relay that answered a relayed stream for a
//!   member that it has no path to it, within the relays the stream
//!   allowed after it, is tried for that member with as many again only
//!   after every other relay, so the next attempt moves on to the next
//!   relays first. A mark demotes and never leaves a relay out: the path
//!   may come back without any event this worker sees. Only the relay's
//!   own answer marks it; a link that closed or an open given up does
//!   not. One attempt marks at most as many relays as it
//!   opens streams. A mark ends on events, never on a count: when the
//!   member lists other members than when it was marked, when a link to
//!   the relay or to the member opens, and with the membership verdict on
//!   either.
//! - **Direct links to voters.** A hold's contender wants a direct link to
//!   each of its voters, so that its frames take one hop and each voter
//!   sees a path from it, as a handover to it needs (protocol section
//!   9.8). The machine asks for a dial to each wanted member that no open
//!   direct link serves and no dial is under way to, whether or not it is
//!   unlinked: whoever waits for the member goes on through relays
//!   meanwhile, and never waits for this dial. Each dial has a number, and
//!   only the outcome of the dial under way counts. A dial ends on events
//!   only: a link that opens or fails, membership suspecting the member,
//!   which stops the dial, or its verdict. A wanted member is dialed at
//!   most twice in a round: after a dial that ends without a link, or a
//!   direct link that closes, it is dialed again when the hold's wish
//!   changes or its link closes, until it was dialed twice, and otherwise
//!   at the next round. The record of a failed direct link is the one the
//!   gate above keeps. A contender wants at most as many as it has voters.
//!
//! The rest of the link table moves here next (docs/architecture.md, "The
//! deterministic core").

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

/// One input to the `links` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// A membership round.
    Round,
    /// News of this member: it joined, recovered, or announced a new
    /// record.
    News(WorkerId),
    /// A link to this address is wanted, and none is pooled.
    Dial(String),
    /// An attempt to open a link to this address failed.
    Failed(String),
    /// A link to this address opened.
    Opened(String),
    /// A link to this member is wanted: directly, or through relays?
    Direct(WorkerId),
    /// A direct link to this member failed (`true`) or opened (`false`),
    /// whichever side opened it.
    DirectFailed(WorkerId, bool),
    /// This relay answered that it has no path to this member.
    NoPath {
        /// The relay.
        relay: WorkerId,
        /// The member it has no path to.
        to: WorkerId,
        /// The relays the path could pass through, the relay's own place
        /// included.
        hops: u8,
        /// The members `to` lists now.
        via: Vec<WorkerId>,
    },
    /// Membership says this member lists these members.
    Via(WorkerId, Vec<WorkerId>),
    /// A link to this member opened, direct or relayed.
    Linked(WorkerId),
    /// The membership verdict: this member left the view.
    Gone(WorkerId),
    /// The hold `name` wants direct links to these members now, and to no
    /// other.
    Want(String, BTreeSet<WorkerId>),
    /// The dial this machine asked for with this number ended: a direct
    /// link opened (`true`) or none did.
    Dialled(WorkerId, u64, bool),
    /// A direct link to this member closed.
    DirectClosed(WorkerId),
    /// Membership suspects this member.
    Suspected(WorkerId),
}

/// One output of the `links` state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Open a link to this address.
    Dial(String),
    /// Do not: the address failed since the last membership round.
    Refuse(String),
    /// Try a direct link to this member (`true`), or go through relays.
    Direct(WorkerId, bool),
    /// Dial this member, for a direct link that is wanted, and wait for
    /// nothing; the number names the dial.
    Link(WorkerId, u64),
    /// Stop the dial with this number to this member: it ended.
    Stop(WorkerId, u64),
}

/// The `links` state machine. See the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinksMachine {
    /// The addresses an attempt failed to since the last round.
    failed: BTreeSet<String>,
    /// The members a direct link failed to since the last round, or since
    /// news of them.
    direct: BTreeSet<WorkerId>,
    /// The relays that answered they have no path to a member, by the
    /// member.
    no_path: BTreeMap<WorkerId, Marks>,
    /// The members each hold wants direct links to.
    wanted: BTreeMap<String, BTreeSet<WorkerId>>,
    /// The members an open direct link serves.
    direct_up: BTreeSet<WorkerId>,
    /// The members a dial asked for is under way to, with its number.
    dialling: BTreeMap<WorkerId, u64>,
    /// Dials asked for so far, which numbers them.
    dials: u64,
    /// The members dialed this round, with how often.
    tries: BTreeMap<WorkerId, u8>,
}

/// The relays marked for one member.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
    /// What the member listed when the first of them was marked.
    via: Vec<WorkerId>,
    /// The relays, by the hops the path could pass through.
    relays: BTreeSet<(WorkerId, u8)>,
}

impl LinksMachine {
    /// The members that are unlinked now.
    pub(crate) fn unlinked(&self) -> impl Iterator<Item = WorkerId> + '_ {
        self.direct.iter().copied()
    }

    /// The relays that answered that they have no path to `to` over `hops`
    /// relays, and whose mark holds.
    pub(crate) fn no_path(&self, to: WorkerId, hops: u8) -> BTreeSet<WorkerId> {
        (self.no_path.get(&to).into_iter())
            .flat_map(|m| m.relays.iter())
            .filter(|&&(_, h)| h == hops)
            .map(|&(relay, _)| relay)
            .collect()
    }

    /// Asks for a dial to each wanted member that no open direct link
    /// serves, no dial is under way to, and that was dialed less than twice
    /// this round, whether or not it is unlinked.
    fn link_wanted(&mut self, out: &mut Vec<Output>) {
        let wanted: BTreeSet<WorkerId> = self.wanted.values().flatten().copied().collect();
        for id in wanted {
            let served = self.direct_up.contains(&id) || self.dialling.contains_key(&id);
            let tries = self.tries.entry(id).or_default();
            if !served && *tries < 2 {
                *tries += 1;
                self.dials += 1;
                self.dialling.insert(id, self.dials);
                out.push(Output::Link(id, self.dials));
            }
        }
    }

    /// Stops the dial under way to `id`, if any.
    fn end_dial(&mut self, id: WorkerId, out: &mut Vec<Output>) {
        if let Some(number) = self.dialling.remove(&id) {
            out.push(Output::Stop(id, number));
        }
    }

    /// Ends the marks that name `id`, as the relay or as the member.
    fn unmark(&mut self, id: WorkerId) {
        self.no_path.remove(&id);
        self.no_path.retain(|_, m| {
            m.relays.retain(|&(relay, _)| relay != id);
            !m.relays.is_empty()
        });
    }
}

impl Machine for LinksMachine {
    type Input = Input;
    type Output = Output;

    fn step(&mut self, input: Input, out: &mut Vec<Output>) {
        match input {
            Input::Round => {
                self.failed.clear();
                self.direct.clear();
                self.tries.clear();
                self.link_wanted(out);
            }
            Input::News(id) => {
                self.direct.remove(&id);
            }
            Input::Dial(addr) => match self.failed.contains(&addr) {
                true => out.push(Output::Refuse(addr)),
                false => out.push(Output::Dial(addr)),
            },
            Input::Failed(addr) => {
                self.failed.insert(addr);
            }
            Input::Opened(addr) => {
                self.failed.remove(&addr);
            }
            Input::Direct(id) => out.push(Output::Direct(id, !self.direct.contains(&id))),
            Input::DirectFailed(id, true) => {
                self.direct.insert(id);
            }
            Input::DirectFailed(id, false) => {
                self.direct.remove(&id);
                self.direct_up.insert(id);
                self.dialling.remove(&id);
            }
            Input::NoPath {
                relay,
                to,
                hops,
                via,
            } => {
                let marks = self.no_path.entry(to).or_default();
                if marks.via != via {
                    // Marks made while it listed others no longer hold.
                    *marks = Marks {
                        via,
                        relays: BTreeSet::new(),
                    };
                }
                marks.relays.insert((relay, hops));
            }
            Input::Via(to, via) => {
                if self.no_path.get(&to).is_some_and(|m| m.via != via) {
                    self.no_path.remove(&to);
                }
            }
            Input::Linked(id) => self.unmark(id),
            Input::Gone(id) => {
                self.end_dial(id, out);
                self.direct.remove(&id);
                self.unmark(id);
                self.direct_up.remove(&id);
                self.tries.remove(&id);
            }
            Input::Want(name, members) => {
                match members.is_empty() {
                    true => self.wanted.remove(&name),
                    false => self.wanted.insert(name, members),
                };
                self.link_wanted(out);
            }
            Input::Dialled(id, number, opened) => {
                // Only the dial under way counts: one that ended before
                // tells nothing new.
                if self.dialling.get(&id) == Some(&number) {
                    self.dialling.remove(&id);
                    if opened {
                        self.direct_up.insert(id);
                    }
                }
            }
            Input::DirectClosed(id) => {
                self.direct_up.remove(&id);
                self.link_wanted(out);
            }
            Input::Suspected(id) => self.end_dial(id, out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::{law, run};

    /// A failed address is not dialed again until the next round, or a
    /// link to it opens.
    #[test]
    fn a_failed_address_is_dialed_again_from_the_next_round() {
        let mut m = LinksMachine::default();
        let a = || "quic://10.0.0.1:43100".to_string();
        let trace = run(
            &mut m,
            [Input::Dial(a()), Input::Failed(a()), Input::Dial(a())],
        );
        assert_eq!(trace[0], [Output::Dial(a())]);
        assert_eq!(trace[2], [Output::Refuse(a())]);
        m.step(Input::Round, &mut Vec::new());
        assert_eq!(run(&mut m, [Input::Dial(a())])[0], [Output::Dial(a())]);
        m.step(Input::Failed(a()), &mut Vec::new());
        m.step(Input::Opened(a()), &mut Vec::new());
        assert_eq!(run(&mut m, [Input::Dial(a())])[0], [Output::Dial(a())]);
    }

    /// A relay with no path to a member stays marked whatever the rounds,
    /// until the member lists others, a link to either opens, or the
    /// verdict on either.
    #[test]
    fn a_relay_with_no_path_stays_marked_until_an_event_ends_it() {
        let mut m = LinksMachine::default();
        let mut out = Vec::new();
        let no_path = |relay, to, hops| Input::NoPath {
            relay,
            to,
            hops,
            via: vec![2, 3],
        };
        m.step(no_path(2, 9, 2), &mut out);
        m.step(no_path(3, 9, 2), &mut out);
        m.step(no_path(3, 8, 2), &mut out);
        assert_eq!(m.no_path(9, 2), BTreeSet::from([2, 3]));
        // A path over more relays may still exist.
        m.step(no_path(4, 9, 1), &mut out);
        assert_eq!(m.no_path(9, 2), BTreeSet::from([2, 3]));
        for _ in 0..100 {
            m.step(Input::Round, &mut out);
        }
        assert_eq!(m.no_path(9, 2), BTreeSet::from([2, 3]));
        // The same list ends nothing; another ends the marks for 9 only.
        m.step(Input::Via(9, vec![2, 3]), &mut out);
        assert_eq!(m.no_path(9, 2), BTreeSet::from([2, 3]));
        m.step(Input::Via(9, vec![2, 5]), &mut out);
        assert!(m.no_path(9, 2).is_empty() && m.no_path(9, 1).is_empty());
        assert_eq!(m.no_path(8, 2), BTreeSet::from([3]));
        // A link to the relay, or to the member, ends them.
        m.step(no_path(2, 9, 2), &mut out);
        m.step(no_path(3, 9, 2), &mut out);
        m.step(Input::Linked(3), &mut out);
        assert_eq!(m.no_path(9, 2), BTreeSet::from([2]));
        assert!(m.no_path(8, 2).is_empty());
        m.step(Input::Linked(9), &mut out);
        assert!(m.no_path(9, 2).is_empty());
        // So does a verdict.
        m.step(no_path(2, 9, 2), &mut out);
        m.step(Input::Gone(2), &mut out);
        assert!(m.no_path(9, 2).is_empty());
        m.step(no_path(2, 9, 2), &mut out);
        m.step(Input::Gone(9), &mut out);
        assert!(m.no_path(9, 2).is_empty());
        assert!(out.is_empty());
        assert!(m.no_path.is_empty());
    }

    /// A member stays unlinked until the next round, news of it, or a
    /// direct link to it that opens; news of another member ends nothing.
    #[test]
    fn a_member_stays_unlinked_until_the_next_round_or_news_of_it() {
        let mut m = LinksMachine::default();
        let direct = |m: &mut LinksMachine| run(m, [Input::Direct(7)])[0].clone();
        m.step(Input::DirectFailed(7, true), &mut Vec::new());
        assert_eq!(direct(&mut m), [Output::Direct(7, false)]);
        m.step(Input::News(8), &mut Vec::new());
        assert_eq!(direct(&mut m), [Output::Direct(7, false)]);
        m.step(Input::Round, &mut Vec::new());
        assert_eq!(direct(&mut m), [Output::Direct(7, true)]);

        m.step(Input::DirectFailed(7, true), &mut Vec::new());
        m.step(Input::News(7), &mut Vec::new());
        assert_eq!(direct(&mut m), [Output::Direct(7, true)]);

        m.step(Input::DirectFailed(7, true), &mut Vec::new());
        m.step(Input::DirectFailed(7, false), &mut Vec::new());
        assert_eq!(direct(&mut m), [Output::Direct(7, true)]);
    }

    /// A wanted member is dialed once, whatever the rounds, while the dial
    /// is under way or a direct link serves it, unlinked or not; again when
    /// a dial ended without a link or its link closed, twice in a round at
    /// most.
    #[test]
    fn a_voter_is_dialed_once_until_an_event_ends_the_dial() {
        let mut m = LinksMachine::default();
        let want = |ids: &[WorkerId]| Input::Want("lead".into(), ids.iter().copied().collect());
        assert_eq!(
            run(&mut m, [want(&[7, 8])])[0],
            [Output::Link(7, 1), Output::Link(8, 2)]
        );
        // A member that is unlinked is dialed all the same.
        m.step(Input::DirectFailed(9, true), &mut Vec::new());
        assert_eq!(run(&mut m, [want(&[7, 8, 9])])[0], [Output::Link(9, 3)]);
        for _ in 0..3 {
            for out in run(&mut m, [Input::Round]) {
                assert!(out.is_empty(), "a dial under way is asked for again");
            }
        }
        m.step(Input::Dialled(7, 1, true), &mut Vec::new());
        m.step(Input::DirectFailed(8, false), &mut Vec::new());
        assert_eq!(run(&mut m, [Input::Dialled(9, 3, false)])[0], []);
        assert_eq!(
            run(&mut m, [Input::DirectClosed(9)])[0],
            [Output::Link(9, 4)]
        );
        m.step(Input::Dialled(9, 4, false), &mut Vec::new());
        assert_eq!(
            run(&mut m, [Input::DirectClosed(9)])[0],
            [Output::Link(9, 5)]
        );
        m.step(Input::Dialled(9, 5, false), &mut Vec::new());
        // Dialed twice this round: the next round dials again.
        assert_eq!(run(&mut m, [Input::DirectClosed(9)])[0], []);
        assert_eq!(run(&mut m, [Input::Round])[0], [Output::Link(9, 6)]);
        assert_eq!(
            run(&mut m, [Input::DirectClosed(7)])[0],
            [Output::Link(7, 7)]
        );
        // A link that opens and closes again in the same round waits for
        // the next round: two dials in a round at most.
        m.step(Input::Dialled(7, 7, true), &mut Vec::new());
        assert_eq!(
            run(&mut m, [Input::DirectClosed(7)])[0],
            [Output::Link(7, 8)]
        );
        m.step(Input::Dialled(7, 8, true), &mut Vec::new());
        assert_eq!(run(&mut m, [Input::DirectClosed(7)])[0], []);
        assert_eq!(run(&mut m, [Input::Round])[0], [Output::Link(7, 9)]);
        // A member no hold wants is not dialed.
        m.step(want(&[]), &mut Vec::new());
        m.step(Input::Gone(9), &mut Vec::new());
        m.step(Input::Dialled(7, 9, false), &mut Vec::new());
        assert_eq!(
            run(&mut m, [Input::Round, Input::DirectClosed(8)]),
            [[], []]
        );
    }

    /// Suspicion stops a dial under way, and the member is dialed once at
    /// the next round: the outcome of the dial it stopped counts no more.
    #[test]
    fn suspicion_stops_a_dial_and_the_next_round_dials_once() {
        let mut m = LinksMachine::default();
        let want = Input::Want("lead".into(), [7].into());
        assert_eq!(run(&mut m, [want])[0], [Output::Link(7, 1)]);
        assert_eq!(run(&mut m, [Input::Suspected(7)])[0], [Output::Stop(7, 1)]);
        assert_eq!(run(&mut m, [Input::Round])[0], [Output::Link(7, 2)]);
        // The stopped dial's outcome comes late: it ends nothing, and the
        // dial under way is not asked for again.
        assert_eq!(run(&mut m, [Input::Dialled(7, 1, false)])[0], []);
        assert_eq!(run(&mut m, [Input::DirectClosed(7)])[0], []);
        m.step(Input::Dialled(7, 2, false), &mut Vec::new());
        assert_eq!(
            run(&mut m, [Input::DirectClosed(7)])[0],
            [Output::Link(7, 3)]
        );
        m.step(Input::Dialled(7, 3, false), &mut Vec::new());
        assert_eq!(run(&mut m, [Input::DirectClosed(7)])[0], []);
    }

    #[test]
    fn the_links_machine_obeys_the_laws_of_state_machines() {
        let mut x = 7u64;
        let inputs: Vec<Input> = (0..400)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                let addr = format!("quic://10.0.0.{}:1", (x >> 61) % 4);
                let (w, v) = ((x >> 61) % 4, (x >> 58) % 4);
                match (x >> 40) % 19 {
                    15 => Input::Want(format!("h{}", (x >> 30) % 2), [w, v].into()),
                    16 => Input::Dialled(w, (x >> 30) % 4, (x >> 32).is_multiple_of(2)),
                    17 => Input::DirectClosed(w),
                    18 => Input::Suspected(w),
                    11 => Input::NoPath {
                        relay: w,
                        to: v,
                        hops: 1 + (x >> 20) as u8 % 2,
                        via: vec![(x >> 30) % 2],
                    },
                    12 => Input::Via(v, vec![(x >> 30) % 2]),
                    13 => Input::Linked(w),
                    14 => Input::Gone(w),
                    8 => Input::Direct((x >> 61) % 4),
                    9 => Input::DirectFailed((x >> 61) % 4, true),
                    10 => Input::DirectFailed((x >> 61) % 4, false),
                    0 => Input::Failed(addr),
                    1 => Input::Opened(addr),
                    2 | 3 => Input::Dial(addr),
                    4 => Input::Round,
                    _ => Input::News((x >> 61) % 4),
                }
            })
            .collect();
        law::determinism(LinksMachine::default, &inputs).unwrap();
        law::whole_state(LinksMachine::default(), &inputs[..60]).unwrap();
    }
}
