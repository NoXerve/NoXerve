//! A worker of the bus that starts again.

use noxerve_placement::WorkerId;
use noxerve_replication::effect::Claim;

use super::{Bus, Event, Worker};

impl Bus {
    /// Worker `id` starts again after a crash: a new start, with what its
    /// data directory and its voter keep.
    pub(super) fn restart(&mut self, id: WorkerId) {
        let w = self.workers.get_mut(&id).expect("a worker");
        // A new start: a fresh core, its lines kept after the
        // earlier start's.
        let lines = std::mem::take(&mut w.core.lines);
        let knew = w.stored.iter().chain(&w.catch_up_list).copied();
        let vote = w.vote.restarted(w.catching_up.then(|| knew.collect()));
        let join = std::mem::take(&mut w.join);
        let (chosen, used, stored, asking, catching_up) = (
            w.chosen.take(),
            w.used.take(),
            std::mem::take(&mut w.stored),
            std::mem::take(&mut w.catch_up_list),
            w.catching_up,
        );
        *w = Worker::new(id, w.incarnation + 1, w.pace, self.blobs.open(id));
        w.core.lines = lines;
        w.chosen = chosen;
        w.used = used;
        w.stored = stored;
        w.catch_up_list = asking;
        w.catching_up = catching_up;
        w.vote = vote;
        w.join = join;
        // The runs of the earlier starts are over: what waits for
        // them wakes, as a change of the view wakes it.
        let over: Vec<Claim> = self
            .waiting
            .keys()
            .copied()
            .filter(|c| c.worker == id)
            .collect();
        for claim in over {
            self.wake(claim);
        }
        // The others' links to the new start open as it joins. One
        // in limbo, which watches the start that admitted it, learns
        // so that the start is gone.
        let others: Vec<WorkerId> = self.workers.keys().copied().collect();
        for at in others.into_iter().filter(|&w| w != id) {
            let (of, opened) = (id, true);
            self.at(40, Event::Link { at, of, opened });
            let start = self.workers[&at].incarnation;
            self.at(40, Event::LaterStart { at, of, start });
        }
        self.join(id);
    }
}
