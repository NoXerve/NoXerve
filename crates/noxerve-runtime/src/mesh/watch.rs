//! The watches that workers in limbo keep on a member: each waits for the
//! start that admitted its worker to leave the member's view (protocol.md,
//! section 9.7). A watch is answered on an event, never on a clock: a
//! change of the view, a later start heard of, or this worker's own entry
//! into its group.

use super::*;

/// The watches kept, by the worker that asked and the start it watches:
/// the link it asked on, and its request id.
pub(super) type Watches = BTreeMap<(WorkerId, wire::Start), (Arc<Link>, u64)>;

impl Mesh {
    /// A worker asks on `link` to hear once `watch.start` leaves this
    /// worker's view.
    pub(super) fn watch_start(self: &Arc<Self>, link: &Arc<Link>, watch: wire::WatchStart) {
        if !link.is_member() {
            let why = "it is not of this worker's group".to_string();
            return self.refuse(link, watch.id, RefusedReason::Denied, why);
        }
        let key = (link.worker, watch.start);
        let entry = (link.clone(), watch.id);
        self.watches
            .lock()
            .expect("watches lock")
            .insert(key, entry);
        self.check_watches();
    }

    /// Answers each watch whose start has left this worker's view, once
    /// it is in its group; refuses them all once it has left it. Until it
    /// is in its group, they wait.
    pub(super) fn check_watches(&self) {
        let (joined, left) = self
            .with_membership(|m| (m.is_joined(), m.has_left()))
            .unwrap_or_default();
        if !joined && !left {
            return;
        }
        let mut watches = self.watches.lock().expect("watches lock");
        watches.retain(|&(_, start), (link, id)| {
            if link.is_closed() {
                return false;
            }
            let frame = match self.gone(start) {
                _ if left => Frame::Refused(Refused {
                    id: *id,
                    reason: RefusedReason::NotAnnounced,
                    message: "this worker has left its group".into(),
                    incarnation: None,
                }),
                Some(later) => Frame::StartGone(wire::StartGone {
                    id: *id,
                    start,
                    later,
                }),
                None => return true,
            };
            let _ = link.post(&frame);
            false
        });
    }

    /// Whether `start` has left this worker's view, and the later start of
    /// its worker known if one passed it: its worker is not in the view,
    /// or a later start of it is known.
    fn gone(&self, start: wire::Start) -> Option<Option<u64>> {
        if let Some(later) = self.starts.passing(start.worker, start.incarnation) {
            return Some(Some(later));
        }
        let in_view = self.with_membership(|m| m.status(start.worker).is_some_and(|s| s.in_view()));
        (!in_view.unwrap_or(false)).then_some(None)
    }

    /// The link closed: the watches asked on it are dropped.
    pub(super) fn drop_watches(&self, link: u64) {
        let mut watches = self.watches.lock().expect("watches lock");
        watches.retain(|_, (l, _)| l.id != link);
    }
}

#[cfg(test)]
mod tests;
