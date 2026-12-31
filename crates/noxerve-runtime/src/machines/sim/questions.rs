//! The questions of a catch-up on the bus, a question that no link took
//! and a kept question answered again.

use noxerve_placement::WorkerId;

use super::super::pins;
use super::{Bus, Event, Input};

impl Bus {
    /// No link took a question of `asker` to `to`, which is down or out of
    /// reach: the asker asks again once its view changes.
    pub(super) fn unsent(&mut self, asker: WorkerId, to: WorkerId) {
        if self.workers[&asker].up {
            self.input(asker, Input::Pins(pins::Input::Unsent(to)));
        }
    }

    /// Worker `id` answers again the questions of `asker` it kept, each
    /// over the link it came by, unless that link broke: the asker asks
    /// again then.
    pub(super) fn push(&mut self, id: WorkerId, asker: WorkerId) {
        let now = self.life(id, asker);
        let w = self.workers.get_mut(&id).expect("a worker");
        let of_asker = |(a, _): &(WorkerId, u64), _: &mut _| *a == asker;
        let kept: Vec<_> = w.kept.extract_if(.., of_asker).collect();
        for ((from, life), (listing, after, all)) in kept {
            if life != now {
                continue;
            }
            let again = Event::PinQuery {
                from,
                to: id,
                id: listing,
                after,
                all,
                pushed: true,
                life,
            };
            self.at(0, again);
        }
    }
}
