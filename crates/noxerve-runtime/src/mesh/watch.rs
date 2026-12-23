//! The watches that workers in limbo keep on a member: each waits for the
//! start that admitted its worker to leave the member's view (protocol.md,
//! section 9.7). A watch is answered on an event, never on a clock: a
//! change of the view, a later start heard of, or this worker's own entry
//! into its group. An event about a worker visits only the watches on
//! that worker's starts.

use super::*;

/// A watch kept: the worker that asked, the link it asked on, and its
/// request id.
type Kept = (WorkerId, Arc<Link>, u64);

/// The watches kept, by the worker watched, then the start watched and the
/// worker that asked; and the keys of those asked on each link.
#[derive(Default)]
pub(super) struct Watches {
    by_worker: BTreeMap<WorkerId, BTreeMap<(u64, WorkerId), Kept>>,
    by_link: BTreeMap<u64, BTreeSet<(WorkerId, u64, WorkerId)>>,
    /// The watches an event looked at, for the tests.
    #[cfg(test)]
    pub(super) visits: usize,
}

impl Watches {
    fn insert(&mut self, start: wire::Start, kept: Kept) {
        let key = (start.incarnation, kept.0);
        let link = kept.1.id;
        let watches = self.by_worker.entry(start.worker).or_default();
        if let Some((_, earlier, _)) = watches.insert(key, kept) {
            self.unlink(earlier.id, (start.worker, key.0, key.1));
        }
        let keys = self.by_link.entry(link).or_default();
        keys.insert((start.worker, key.0, key.1));
    }

    fn unlink(&mut self, link: u64, key: (WorkerId, u64, WorkerId)) {
        if let Some(keys) = self.by_link.get_mut(&link) {
            keys.remove(&key);
            if keys.is_empty() {
                self.by_link.remove(&link);
            }
        }
    }

    /// Takes out the watches on `worker`'s starts that `answer` gives a
    /// frame for, with that frame.
    fn answer(
        &mut self,
        worker: WorkerId,
        mut answer: impl FnMut(wire::Start, u64) -> Option<Frame>,
    ) -> Vec<(Arc<Link>, Frame)> {
        let Some(watches) = self.by_worker.get_mut(&worker) else {
            return Vec::new();
        };
        let mut answered = Vec::new();
        let mut unlinked = Vec::new();
        #[cfg(test)]
        let mut visits = 0;
        watches.retain(|&(incarnation, asker), (_, link, id)| {
            #[cfg(test)]
            {
                visits += 1;
            }
            let start = wire::Start {
                worker,
                incarnation,
            };
            let frame = match link.is_closed() {
                true => None,
                false => match answer(start, *id) {
                    Some(frame) => Some(frame),
                    None => return true,
                },
            };
            unlinked.push((link.id, (worker, incarnation, asker)));
            answered.extend(frame.map(|f| (link.clone(), f)));
            false
        });
        if watches.is_empty() {
            self.by_worker.remove(&worker);
        }
        for (link, key) in unlinked {
            self.unlink(link, key);
        }
        #[cfg(test)]
        {
            self.visits += visits;
        }
        answered
    }

    /// The workers watched.
    fn watched(&self) -> Vec<WorkerId> {
        self.by_worker.keys().copied().collect()
    }

    /// The number of watches kept.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_worker.values().map(BTreeMap::len).sum()
    }
}

impl Mesh {
    /// Pools `link`, a member's that has just said hello, unless another
    /// open link of the same start serves that worker, and is direct if
    /// `link` is: then it waits for a frame that is not a watch, so that a
    /// link that only carries a watch never takes the place of the
    /// worker's own.
    pub(super) fn pool_greeted(&self, link: &Arc<Link>) {
        let pool = self.pool.lock().expect("pool lock");
        // A direct link takes the place of a relayed one at once: its
        // frames take one hop.
        let kept = pool.get(&link.worker).is_some_and(|l| {
            !Arc::ptr_eq(l, link)
                && !l.is_closed()
                && l.incarnation() == link.incarnation()
                && (link.relayed || !l.relayed)
        });
        drop(pool);
        match kept {
            true => link.unpooled.store(true, Ordering::Relaxed),
            false => self.pool_member(link),
        }
    }

    /// Pools `link`, which waited, once it carries a frame that is not a
    /// watch.
    pub(super) fn pool_used(&self, link: &Arc<Link>, frame: &Frame) {
        let watch = matches!(frame, Frame::Hello(_) | Frame::WatchStart(_));
        if !watch && link.unpooled.swap(false, Ordering::Relaxed) {
            self.pool_member(link);
        }
    }

    /// A worker asks on `link` to hear once `watch.start` leaves this
    /// worker's view.
    pub(super) fn watch_start(self: &Arc<Self>, link: &Arc<Link>, watch: wire::WatchStart) {
        if !link.is_member() {
            let why = "it is not of this worker's group".to_string();
            return self.refuse(link, watch.id, RefusedReason::Denied, why);
        }
        // A link that carries a watch serves no other purpose: the asker
        // reads no other frame on it.
        link.unpooled.store(false, Ordering::Relaxed);
        let mut pool = self.pool.lock().expect("pool lock");
        if pool.get(&link.worker).is_some_and(|l| Arc::ptr_eq(l, link)) {
            pool.remove(&link.worker);
        }
        drop(pool);
        // The start watched is this one, which runs.
        if watch.start.worker == self.me && watch.start.incarnation == self.incarnation {
            let why = "this worker is that start, and runs".to_string();
            return self.refuse(link, watch.id, RefusedReason::Unknown, why);
        }
        // A later start of the worker watched says so at once.
        if let Some(gone) = joining::successor(self.me, self.incarnation, &watch) {
            let _ = link.post(&Frame::StartGone(gone));
            return;
        }
        let kept = (link.worker, link.clone(), watch.id);
        let mut watches = self.watches.lock().expect("watches lock");
        watches.insert(watch.start, kept);
        drop(watches);
        self.check_watches(Some(watch.start.worker));
    }

    /// Answers each watch on `worker`'s starts, or on every worker's if
    /// `None`, whose start has left this worker's view, once it is in its
    /// group; refuses them once it has left it. Until it is in its group,
    /// they wait.
    pub(super) fn check_watches(&self, worker: Option<WorkerId>) {
        let workers = match worker {
            Some(worker) => vec![worker],
            None => self.watches.lock().expect("watches lock").watched(),
        };
        // One look at the view, for every worker the event is about.
        let Some((joined, left, in_view)) = self.with_membership(|m| {
            let in_view = |w: &WorkerId| m.status(*w).is_some_and(|s| s.in_view());
            let in_view: BTreeSet<WorkerId> = workers.iter().copied().filter(in_view).collect();
            (m.is_joined(), m.has_left(), in_view)
        }) else {
            return;
        };
        if !joined && !left {
            return;
        }
        let mut answered = Vec::new();
        let mut watches = self.watches.lock().expect("watches lock");
        for worker in workers {
            let gone = |start: wire::Start| match self.starts.passing(worker, start.incarnation) {
                Some(later) => Some(Some(later)),
                None => (!in_view.contains(&worker)).then_some(None),
            };
            answered.extend(watches.answer(worker, |start, id| {
                if left {
                    return Some(Frame::Refused(Refused {
                        id,
                        reason: RefusedReason::NotAnnounced,
                        message: "this worker has left its group".into(),
                        incarnation: None,
                    }));
                }
                let later = gone(start)?;
                Some(Frame::StartGone(wire::StartGone { id, start, later }))
            }));
        }
        drop(watches);
        for (link, frame) in answered {
            let _ = link.post(&frame);
        }
    }

    /// The number of watches this worker keeps.
    #[cfg(test)]
    pub(crate) fn watches_kept(&self) -> usize {
        self.watches.lock().expect("watches lock").len()
    }

    /// The link closed: the watches asked on it are dropped.
    pub(super) fn drop_watches(&self, link: u64) {
        let mut watches = self.watches.lock().expect("watches lock");
        let Some(keys) = watches.by_link.remove(&link) else {
            return;
        };
        for (worker, incarnation, asker) in keys {
            if let Some(kept) = watches.by_worker.get_mut(&worker) {
                kept.remove(&(incarnation, asker));
                if kept.is_empty() {
                    watches.by_worker.remove(&worker);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
