//! The links of the bus, as the runtime has them. Frames go on a link,
//! and a link carries them whole, in order, or not at all
//! (docs/protocol.md, section 3).
//!
//! Two workers have one link at a time, numbered by its **life**, as the
//! runtime numbers its links. A link that breaks, as a frame on it is
//! lost, and every link of a worker that crashes or ends its start, give
//! way to the next life. A frame goes on the life of its link as it is sent, and
//! an answer, a push or a reply on the life its question came by, as the
//! runtime answers over the link a question came on. The frames of one
//! life arrive each way in the order they went, and none of them arrives
//! once that life is over. Every frame the bus carries between workers
//! takes this one way, membership messages, catch-up questions and
//! answers, a hold's requests, calls and their replies, and blobs alike.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;

use super::{Bus, Event, blobs};

/// The lives of the links between workers, and when the last frame sent
/// each way arrives.
#[derive(Debug, Default)]
pub(super) struct Lives {
    /// The life of each link, by its two workers, the smaller first.
    lives: BTreeMap<(WorkerId, WorkerId), u64>,
    /// The time the last frame sent from a worker to another arrives.
    last: BTreeMap<(WorkerId, WorkerId), u64>,
}

impl Lives {
    /// The life the link between `a` and `b` is in.
    pub(super) fn life(&self, a: WorkerId, b: WorkerId) -> u64 {
        self.lives.get(&(a.min(b), a.max(b))).copied().unwrap_or(0)
    }

    /// When a frame that `from` sends to `to` now, at `now`, arrives, if
    /// it takes `delay` on its own, and after the one sent before it.
    pub(super) fn arrival(&mut self, now: u64, from: WorkerId, to: WorkerId, delay: u64) -> u64 {
        let last = self.last.entry((from, to)).or_default();
        *last = (*last + 1).max(now + delay);
        *last
    }

    /// The link between `a` and `b` breaks, and what it carries is lost.
    pub(super) fn break_link(&mut self, a: WorkerId, b: WorkerId) {
        *self.lives.entry((a.min(b), a.max(b))).or_default() += 1;
    }

    /// The start of worker `id` is over, so each of its links to `workers`
    /// breaks, and what it sent itself is lost.
    pub(super) fn ended(&mut self, id: WorkerId, workers: impl IntoIterator<Item = WorkerId>) {
        for other in workers {
            self.break_link(id, other);
        }
    }
}

impl Event {
    /// The link a frame goes on, as who sends it, who receives it, and the
    /// life of the link it went on.
    fn link(&self) -> Option<(WorkerId, WorkerId, u64)> {
        match *self {
            Event::Deliver { from, to, life, .. }
            | Event::PinQuery { from, to, life, .. }
            | Event::PinAnswer { from, to, life, .. }
            | Event::WorkersQuery { from, to, life, .. }
            | Event::Workers { from, to, life, .. }
            | Event::Propose { from, to, life, .. }
            | Event::Proposed { from, to, life, .. } => Some((from, to, life)),
            Event::Request { from, to, life, .. } => Some((from.0, to, life)),
            Event::Reply { from, to, life, .. } => Some((from, to.0, life)),
            Event::Blob(blobs::Event::Deliver(from, to, life, _))
            | Event::Blob(blobs::Event::Piece(from, to, life, ..)) => Some((from, to, life)),
            _ => None,
        }
    }
}

impl Bus {
    /// Sends `event`, a frame from `from` to `to`, to arrive after `delay`
    /// or after the frame sent on that link before it.
    pub(super) fn post(&mut self, from: WorkerId, to: WorkerId, delay: u64, event: Event) {
        let at = self.lives.arrival(self.now, from, to, delay);
        self.seq += 1;
        self.queue.insert((at, self.seq), event);
    }

    /// The link between `a` and `b` breaks, as a frame on it was lost.
    /// What it carries is lost, each end forgets the questions it kept
    /// over it, and each end hears that it closed, as another opens at
    /// once and what went over the closed one is asked again.
    pub(super) fn break_link(&mut self, a: WorkerId, b: WorkerId) {
        let life = self.life(a, b);
        self.lives.break_link(a, b);
        for (at, of) in [(a, b), (b, a)] {
            let w = self.workers.get_mut(&at).expect("a worker");
            w.kept.retain(|&key, _| key != (of, life));
            self.at(
                1,
                Event::Link {
                    at,
                    of,
                    opened: false,
                },
            );
        }
    }

    /// The life of the link between `a` and `b` now.
    pub(super) fn life(&self, a: WorkerId, b: WorkerId) -> u64 {
        self.lives.life(a, b)
    }

    /// `event` as it arrives, if it does. A frame of a life that is over
    /// is lost. A frame for a start that its door has not let in yet waits
    /// at the door, and comes again, in order, once the start is admitted
    /// or founds ([`Bus::let_in`]).
    ///
    /// This holding is a copy of the door's rule in the runtime. The door
    /// reads only the frames of a join, and holds every other frame of a
    /// link until the worker runs (`joining.rs`, the stage `Held`, and
    /// `joining/replayed.rs`). So a start that nobody admitted has no
    /// membership that a member's gossip could take into a group.
    pub(super) fn arrived(&mut self, event: Event) -> Option<Event> {
        let Some((from, to, life)) = event.link() else {
            return Some(event);
        };
        if self.lives.life(from, to) != life {
            return None;
        }
        let w = self.workers.get_mut(&to).expect("a worker");
        if w.up && !w.let_in {
            w.held.push(event);
            return None;
        }
        Some(event)
    }

    /// The door of worker `id` lets its start in, and the frames it held
    /// come now, in the order they arrived.
    pub(super) fn let_in(&mut self, id: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        w.let_in = true;
        for event in std::mem::take(&mut w.held) {
            self.handle(event);
        }
    }
}

/// The frames of one link arrive in the order they went, whatever each
/// would take on its own. An asker no longer waits for ever when a push
/// overtakes the answer it completes, as it asks again for an answer past
/// its place (docs/protocol.md, section 9.5), so the order is checked here
/// by itself.
#[test]
fn the_frames_of_one_link_arrive_in_the_order_they_went() {
    let mut lives = Lives::default();
    let mut before = 0;
    for (now, delay) in [(0, 30), (1, 1), (2, 12), (3, 1), (4, 29), (40, 2)] {
        let at = lives.arrival(now, 1, 2, delay);
        assert!(
            at > before,
            "sent at {now}, it arrives at {at}, before {before}"
        );
        before = at;
    }
}
