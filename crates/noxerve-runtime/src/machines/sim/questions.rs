//! The questions of a catch-up on the bus: a link that closes under one,
//! a question that no link took, and a kept question answered again.

use noxerve_placement::WorkerId;

use super::super::pins;
use super::{Bus, Event, Input};

impl Bus {
    /// The link between `asker` and `answerer` closed, as a frame on it
    /// was lost: the answerer forgets the question it kept, and the asker
    /// asks again.
    pub(super) fn close(&mut self, asker: WorkerId, answerer: WorkerId) {
        let w = self.workers.get_mut(&answerer).expect("a worker");
        w.kept.remove(&asker);
        let (at, of, opened) = (asker, answerer, false);
        self.at(1, Event::Link { at, of, opened });
    }

    /// No link took a question of `asker` to `to`, which is down or out of
    /// reach: the asker asks again once its view changes.
    pub(super) fn unsent(&mut self, asker: WorkerId, to: WorkerId) {
        if self.workers[&asker].up {
            self.input(asker, Input::Pins(pins::Input::Unsent(to)));
        }
    }

    /// Worker `id` answers again the question of `asker` it kept.
    pub(super) fn push(&mut self, id: WorkerId, asker: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        if let Some((listing, after, all)) = w.kept.remove(&asker) {
            let (from, to) = (asker, id);
            let again = Event::PinQuery {
                from,
                to,
                id: listing,
                after,
                all,
                pushed: true,
            };
            self.at(0, again);
        }
    }
}
