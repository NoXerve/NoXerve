//! The lifecycle of the links between workers, as a pure state machine:
//! when a link opens, which link carries a frame, when a link closes, and
//! when no way takes a frame.
//!
//! This is the model of the runtime's link lifecycle, which its mesh keeps
//! today in asynchronous code. The deterministic core (the mesh split into
//! machines, docs/architecture.md, "The deterministic core") is to take it
//! as the runtime's own links machine. Until then a conformance test of the
//! runtime runs the same sequences of events through this machine and
//! through the mesh, and compares what each reports; the simulation bus of
//! `noxerve-check` drives its links between candidates and voters with it.
//!
//! The rules:
//!
//! - A link between two workers opens when one sends a frame to the other
//!   and a way opens between them: both are up, and nothing cuts them off
//!   in either direction. Each link that opens gets an id of its own,
//!   never used again.
//! - A frame goes on the open link between its two workers. A frame with
//!   no way opens nothing and arrives nowhere: a request with no way is
//!   answered `unreachable`, and is never delivered.
//! - A frame lost with its link closes that link, once: both ends hear of
//!   the close with the link's id. A frame on a link that closed since it
//!   was sent arrives nowhere and closes nothing more.
//! - A worker that stops closes each of its links, and a cut each link
//!   between the two sides.
//!
//! Two laws hold of every run ([`Links::broken`]): a link closes at most
//! once per id, and a request with no way is never delivered.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

/// One input to the [`Links`] machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkInput {
    /// `from` sends a frame to `to`, a request (`request`) or not; `way`
    /// says whether a way between them opens now.
    Send {
        /// The sender.
        from: WorkerId,
        /// The receiver.
        to: WorkerId,
        /// Whether a way between them opens now.
        way: bool,
        /// Whether the frame is a request, which hears of no way.
        request: bool,
    },
    /// The frame on link `id` is lost with it.
    Lost(u64),
    /// A frame on link `id` comes to its receiver.
    Arrive(u64),
    /// The worker stops: each of its links closes.
    Down(WorkerId),
    /// Nothing passes between the two workers any more: their link closes.
    Cut(WorkerId, WorkerId),
}

/// One output of the [`Links`] machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkOutput {
    /// The frame goes on link `id`, which opened for it if `opened`.
    Carried {
        /// The link.
        id: u64,
        /// Whether it opened for this frame.
        opened: bool,
    },
    /// No way took the frame: a request is answered `unreachable`.
    NoWay {
        /// Whether the frame was a request.
        request: bool,
    },
    /// The frame on link `id` is delivered.
    Delivered(u64),
    /// The frame on link `id`, which closed, arrives nowhere.
    Dropped(u64),
    /// Link `id` between the two workers closed: both hear of it.
    Closed {
        /// The link.
        id: u64,
        /// One end, the lesser id.
        a: WorkerId,
        /// The other end.
        b: WorkerId,
    },
}

/// The links between workers: see the module documentation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Links {
    /// The id the next link that opens gets.
    next: u64,
    /// The open link between each two workers, by the pair, least first.
    open: BTreeMap<(WorkerId, WorkerId), u64>,
    /// The ends of each link that opened, by id.
    ends: BTreeMap<u64, (WorkerId, WorkerId)>,
    /// The links that closed.
    closed: BTreeSet<u64>,
    /// The first law a run broke, if any.
    broken: Option<String>,
}

fn pair(a: WorkerId, b: WorkerId) -> (WorkerId, WorkerId) {
    (a.min(b), a.max(b))
}

impl Links {
    /// The first law that a run broke, if any: a link closed twice, or a
    /// request with no way was delivered.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    /// Whether link `id` is open.
    pub fn is_open(&self, id: u64) -> bool {
        self.ends.contains_key(&id) && !self.closed.contains(&id)
    }

    /// The open link between `a` and `b`, if any.
    pub fn link(&self, a: WorkerId, b: WorkerId) -> Option<u64> {
        self.open.get(&pair(a, b)).copied()
    }

    /// Closes link `id`, if it is open.
    fn close(&mut self, id: u64, out: &mut Vec<LinkOutput>) {
        let Some(&(a, b)) = self.ends.get(&id) else {
            return;
        };
        if self.open.get(&(a, b)) != Some(&id) {
            return;
        }
        self.open.remove(&(a, b));
        if !self.closed.insert(id) {
            self.broken
                .get_or_insert_with(|| format!("link {id} closed twice"));
        }
        out.push(LinkOutput::Closed { id, a, b });
    }
}

impl Machine for Links {
    type Input = LinkInput;
    type Output = LinkOutput;

    fn step(&mut self, input: LinkInput, out: &mut Vec<LinkOutput>) {
        match input {
            LinkInput::Send {
                from,
                to,
                way,
                request,
            } => {
                if let Some(&id) = self.open.get(&pair(from, to)) {
                    out.push(LinkOutput::Carried { id, opened: false });
                } else if way {
                    self.next += 1;
                    let id = self.next;
                    self.open.insert(pair(from, to), id);
                    self.ends.insert(id, pair(from, to));
                    out.push(LinkOutput::Carried { id, opened: true });
                } else {
                    out.push(LinkOutput::NoWay { request });
                }
            }
            LinkInput::Lost(id) => self.close(id, out),
            LinkInput::Arrive(id) => match self.is_open(id) {
                true => out.push(LinkOutput::Delivered(id)),
                false => {
                    if !self.ends.contains_key(&id) {
                        self.broken.get_or_insert_with(|| {
                            format!("a frame with no way was delivered, on link {id}")
                        });
                    }
                    out.push(LinkOutput::Dropped(id));
                }
            },
            LinkInput::Down(worker) => {
                let ids: Vec<u64> = (self.open.iter())
                    .filter(|&(&(a, b), _)| a == worker || b == worker)
                    .map(|(_, &id)| id)
                    .collect();
                for id in ids {
                    self.close(id, out);
                }
            }
            LinkInput::Cut(a, b) => {
                if let Some(&id) = self.open.get(&pair(a, b)) {
                    self.close(id, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noxerve_machine::{law, run};

    fn send(from: WorkerId, to: WorkerId, way: bool) -> LinkInput {
        LinkInput::Send {
            from,
            to,
            way,
            request: true,
        }
    }

    #[test]
    fn a_link_opens_once_closes_once_and_a_request_with_no_way_goes_nowhere() {
        let mut l = Links::default();
        let trace = run(
            &mut l,
            [
                send(101, 1, false),
                LinkInput::Cut(101, 1),
                send(101, 1, true),
                send(1, 101, false),
                LinkInput::Lost(1),
                LinkInput::Lost(1),
                LinkInput::Arrive(1),
                send(101, 1, true),
                LinkInput::Down(1),
            ],
        );
        assert_eq!(trace[0], [LinkOutput::NoWay { request: true }]);
        assert_eq!(trace[1], [], "no link opened, none closes");
        assert_eq!(
            trace[2],
            [LinkOutput::Carried {
                id: 1,
                opened: true
            }]
        );
        assert_eq!(
            trace[3],
            [LinkOutput::Carried {
                id: 1,
                opened: false
            }]
        );
        assert_eq!(
            trace[4],
            [LinkOutput::Closed {
                id: 1,
                a: 1,
                b: 101
            }]
        );
        assert_eq!(trace[5], [], "a second loss closes nothing more");
        assert_eq!(trace[6], [LinkOutput::Dropped(1)]);
        assert_eq!(
            trace[7],
            [LinkOutput::Carried {
                id: 2,
                opened: true
            }]
        );
        assert_eq!(
            trace[8],
            [LinkOutput::Closed {
                id: 2,
                a: 1,
                b: 101
            }]
        );
        assert_eq!(l.broken(), None);
    }

    #[test]
    fn the_links_machine_obeys_its_laws_and_those_of_state_machines() {
        // Drawn against a copy that runs alongside: a frame arrives only on
        // a link that opened, as the bus and the mesh deliver nothing else.
        let mut x = 11u64;
        let mut shadow = Links::default();
        let inputs: Vec<LinkInput> = (0..600)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                let (a, b) = ((x >> 61) % 3 + 1, (x >> 58) % 3 + 101);
                let opened = shadow.next.max(1);
                let input = match (x >> 40) % 7 {
                    0 | 1 => send(a, b, !(x >> 20).is_multiple_of(3)),
                    2 => LinkInput::Lost((x >> 30) % opened + 1),
                    3 | 4 if shadow.next > 0 => LinkInput::Arrive((x >> 30) % opened + 1),
                    3 | 4 => send(b, a, true),
                    5 => LinkInput::Down(a),
                    _ => LinkInput::Cut(a, b),
                };
                shadow.step(input.clone(), &mut Vec::new());
                input
            })
            .collect();
        law::determinism(Links::default, &inputs).unwrap();
        law::whole_state(Links::default(), &inputs[..80]).unwrap();
        let mut l = Links::default();
        let trace = run(&mut l, inputs.clone());
        let mut closed = BTreeSet::new();
        for step in &trace {
            for o in step {
                if let LinkOutput::Closed { id, .. } = o {
                    assert!(closed.insert(*id), "link {id} closed twice");
                }
            }
        }
        assert_eq!(l.broken(), None);
        let mut l = Links::default();
        l.step(LinkInput::Arrive(9), &mut Vec::new());
        assert!(l.broken().is_some(), "a frame on a link that never opened");
    }
}
